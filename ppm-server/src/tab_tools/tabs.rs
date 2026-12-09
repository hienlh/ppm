//! `list_tabs` and `close_tabs` (ppm-rs only; the pinned build has neither): the PPM tabs open on each device showing the
//! chat, and closing some of them.
//!
//! Only a browser knows its tabs, so a call goes down the chat's sockets, the way the tab tools' `tab_open` does
//! (`requesting_device`), as one `tabs_request` frame to **every** device showing the chat (or the one `device` names) —
//! unlike `tab_open`, where the first device to answer settles the call, each device answers for its own tabs. The call
//! waits for every device it reached, at most a few seconds, and says which stayed silent. An answer is accepted only from
//! a socket the request was offered to (`chat::socket`), for the session it was asked in.
//!
//! The device decides what it may close, closing through the same path as a tab's × (`closeTabsAsked`), so its layout is
//! saved as when the user closes a tab. It never closes a tab that would lose something: an unsaved editor or database
//! tab, a chat with a draft not sent, a terminal running a command, the chat that asked. Two of those it cannot see alone,
//! so the request carries them: the terminals whose shell runs a command (`terminal::Sessions::busy_ids`), and the chats
//! with a draft stored on the server (`chat_drafts`).
use crate::{
    api::{self, Failure},
    assistant::{device_broker::Canonical, requesting_device::Reached},
    mcp_http::text_result,
    Server,
};
use serde_json::{json, Map, Value};
use std::{
    collections::{HashMap, HashSet},
    panic::{catch_unwind, AssertUnwindSafe},
    sync::{Arc, LazyLock, Mutex},
    time::Duration,
};
use tokio::sync::oneshot;

pub(super) const TOOLS: [&str; 2] = ["list_tabs", "close_tabs"];

/// How long the devices have to list their tabs: reading a store takes milliseconds.
pub(crate) const LIST_WAIT: Duration = Duration::from_millis(4_000);
/// How long the devices have to close tabs and say how it went.
pub(crate) const CLOSE_WAIT: Duration = Duration::from_millis(6_000);
const MAX_PENDING: usize = 64;
const MAX_IN_FLIGHT_PER_SESSION: usize = 2;
const MAX_CLOSE_IDS: usize = 50;
const MAX_ID_CHARS: usize = 200;
const MAX_DEVICE_ARG_CHARS: usize = 100;
/// Largest answer a device may send, as JSON characters.
const MAX_RESULT_CHARS: usize = 256 * 1024;
const MAX_TABS_PER_DEVICE: usize = 500;
const MAX_TITLE_CHARS: usize = 160;
const MAX_FIELD_CHARS: usize = 300;
const MAX_DRAFTS_SENT: usize = 2_000;

pub(crate) const NO_DEVICE: &str = "No PPM window has this chat open, so there are no tabs to read or close. Ask the user to open the chat in PPM.";

/// What a device is asked; the broker adds `type` and `requestId`.
pub(crate) type Deliver = Arc<dyn Fn(&str, &Value, Option<&str>) -> Vec<Reached> + Send + Sync>;

struct Pending {
    session: String,
    /// The sockets the frame went to, once the delivery said; answers that came first wait in `answers`.
    expected: Option<HashSet<u64>>,
    answers: Vec<(u64, Value)>,
    done: Option<oneshot::Sender<()>>,
}
impl Pending {
    fn complete(&self) -> bool {
        self.expected.as_ref().is_some_and(|e| e.iter().all(|s| self.answers.iter().any(|(a, _)| a == s)))
    }
}

/// How a call to the devices ended.
#[derive(Debug, PartialEq)]
pub(crate) enum Gathered {
    NoDevice,
    Busy,
    /// Each answer with the device that sent it, in the order the devices were reached, and the devices that said nothing.
    Answers { answers: Vec<(String, Value)>, silent: Vec<String> },
}

pub(crate) struct TabsBroker {
    /// How long a list and a close wait for the devices.
    waits: (Duration, Duration),
    pending: Mutex<HashMap<String, Pending>>,
    delivery: Mutex<Option<Deliver>>,
    canonical: Mutex<Canonical>,
}

impl Default for TabsBroker {
    fn default() -> Self {
        Self { waits: (LIST_WAIT, CLOSE_WAIT), pending: Mutex::default(), delivery: Mutex::new(None), canonical: Mutex::new(Arc::new(|s| s.to_owned())) }
    }
}

impl TabsBroker {
    #[cfg(test)]
    fn with_waits(list: Duration, close: Duration) -> Self {
        Self { waits: (list, close), ..Self::default() }
    }
    /// The chat engine registers how to reach a session's devices and how to follow a session its provider renamed.
    pub(crate) fn set_delivery(&self, deliver: Option<Deliver>, canonical: Option<Canonical>) {
        *self.delivery.lock().unwrap() = deliver;
        *self.canonical.lock().unwrap() = canonical.unwrap_or_else(|| Arc::new(|s| s.to_owned()));
    }
    fn canon(&self, session: &str) -> String {
        let f = self.canonical.lock().unwrap().clone();
        f(session)
    }

    /// Sends `body` (`{op, …}`) to the session's devices (or the one named) and waits up to `wait` for each to answer.
    pub(crate) async fn request(&self, asked: &str, body: &Value, device: Option<&str>, wait: Duration) -> Gathered {
        let session = self.canon(asked);
        let (id, rx) = {
            let mut pending = self.pending.lock().unwrap();
            if pending.len() >= MAX_PENDING || pending.values().filter(|p| p.session == session).count() >= MAX_IN_FLIGHT_PER_SESSION {
                return Gathered::Busy;
            }
            use base64::Engine;
            let id = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(&uuid::Uuid::new_v4().as_bytes()[..12]);
            let (done, rx) = oneshot::channel();
            pending.insert(id.clone(), Pending { session: session.clone(), expected: None, answers: Vec::new(), done: Some(done) });
            (id, rx)
        };
        // A caller that stops waiting (the MCP call was closed) drops this future: the entry goes with it.
        let _leave = Leave(self, id.clone());
        let mut frame = json!({"type": "tabs_request", "requestId": id});
        if let (Some(out), Some(ask)) = (frame.as_object_mut(), body.as_object()) {
            out.extend(ask.iter().map(|(k, v)| (k.clone(), v.clone())));
        }
        let deliver = self.delivery.lock().unwrap().clone();
        let reached = deliver
            .and_then(|d| catch_unwind(AssertUnwindSafe(|| d(&session, &frame, device))).map_err(|_| log_warn!("tab-tools", "tabs delivery failed for session={session}")).ok())
            .unwrap_or_default();
        {
            let mut pending = self.pending.lock().unwrap();
            if reached.is_empty() {
                pending.remove(&id);
                return Gathered::NoDevice;
            }
            if let Some(p) = pending.get_mut(&id) {
                p.expected = Some(reached.iter().map(|r| r.socket).collect());
                if p.complete() {
                    if let Some(done) = p.done.take() {
                        let _ = done.send(());
                    }
                }
            }
        }
        let _ = tokio::time::timeout(wait, rx).await;
        let p = self.pending.lock().unwrap().remove(&id);
        let answers = p.map(|p| p.answers).unwrap_or_default();
        let mut gathered = Vec::new();
        let mut silent = Vec::new();
        for r in &reached {
            match answers.iter().find(|(s, _)| *s == r.socket) {
                Some((_, v)) => gathered.push((r.device.clone(), v.clone())),
                None => silent.push(r.device.clone()),
            }
        }
        Gathered::Answers { answers: gathered, silent }
    }

    /// A device's answer, from the socket it was offered to; false when no call of this session waits for that socket.
    pub(crate) fn answer(&self, session: &str, socket: u64, result: &Value) -> bool {
        let Some(id) = result["requestId"].as_str() else { return false };
        let session = self.canon(session);
        let mut pending = self.pending.lock().unwrap();
        let Some(p) = pending.get_mut(id) else { return false };
        if p.session != session || p.answers.iter().any(|(s, _)| *s == socket) || p.expected.as_ref().is_some_and(|e| !e.contains(&socket)) {
            return false;
        }
        p.answers.push((socket, result.clone()));
        if p.complete() {
            if let Some(done) = p.done.take() {
                let _ = done.send(());
            }
        }
        true
    }

    /// Whether a call with this id is still waiting.
    pub(crate) fn owns(&self, request_id: &str) -> bool {
        self.pending.lock().unwrap().contains_key(request_id)
    }
}

/// Takes a call's entry out of the broker however its wait ends.
struct Leave<'a>(&'a TabsBroker, String);
impl Drop for Leave<'_> {
    fn drop(&mut self) {
        self.0.pending.lock().unwrap().remove(&self.1);
    }
}

/// The process's one tabs broker; the chat engine registers its delivery.
pub(crate) fn tabs_broker() -> &'static TabsBroker {
    static BROKER: LazyLock<TabsBroker> = LazyLock::new(TabsBroker::default);
    &BROKER
}

/// A device's `tabs_result`, checked for shape and size; `None` for anything else. Its fields are read again, one by one,
/// when the answer is written for the agent.
pub(crate) fn parse_tabs_result(raw: &Value) -> Option<Value> {
    let r = raw.as_object()?;
    if r.get("type")? != "tabs_result" {
        return None;
    }
    let id = r.get("requestId")?.as_str()?;
    if id.len() != 16 || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-') {
        return None;
    }
    r.get("ok")?.as_bool()?;
    if serde_json::to_string(raw).ok()?.encode_utf16().count() > MAX_RESULT_CHARS {
        return None;
    }
    Some(raw.clone())
}

fn cut(v: &Value, max: usize) -> Option<String> {
    let s = v.as_str()?;
    let flat: String = s.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    let units: Vec<u16> = flat.encode_utf16().collect();
    Some(if units.len() > max { format!("{}…", String::from_utf16_lossy(&units[..max - 1])) } else { flat })
}

/// One tab as a device listed it, keeping only the fields the tool promises.
fn tab_entry(t: &Value) -> Option<Value> {
    let id = cut(&t["id"], MAX_ID_CHARS).filter(|s| !s.is_empty())?;
    let mut out = Map::new();
    out.insert("id".into(), json!(id));
    out.insert("type".into(), json!(cut(&t["type"], 40).unwrap_or_default()));
    out.insert("title".into(), json!(cut(&t["title"], MAX_TITLE_CHARS).unwrap_or_default()));
    out.insert("project".into(), cut(&t["project"], MAX_FIELD_CHARS).map_or(Value::Null, Value::from));
    for key in ["active", "focused"] {
        out.insert(key.into(), json!(t[key] == true));
    }
    if let Some(area) = t["area"].as_str().filter(|a| matches!(*a, "grid" | "dock" | "window")) {
        out.insert("area".into(), json!(area));
    }
    for key in ["path", "sessionId", "url"] {
        if let Some(v) = cut(&t[key], MAX_FIELD_CHARS).filter(|s| !s.is_empty()) {
            out.insert(key.into(), json!(v));
        }
    }
    if t["thisChat"] == true {
        out.insert("thisChat".into(), json!(true));
    }
    Some(Value::Object(out))
}

fn device_error(device: &str, v: &Value) -> Value {
    json!({"device": device, "error": cut(&v["error"], MAX_FIELD_CHARS).filter(|e| !e.trim().is_empty()).unwrap_or_else(|| "The device could not do this.".into())})
}

fn device_info(device: &str, v: &Value) -> Map<String, Value> {
    let mut out = Map::new();
    out.insert("device".into(), json!(device));
    if let Some(label) = cut(&v["device"]["label"], 80).filter(|l| !l.is_empty()) {
        out.insert("label".into(), json!(label));
    }
    if let Some(layout) = v["device"]["layout"].as_str().filter(|l| matches!(*l, "phone" | "desktop")) {
        out.insert("layout".into(), json!(layout));
    }
    out
}

fn plural(n: usize, word: &str) -> String {
    format!("{n} {word}{}", if n == 1 { "" } else { "s" })
}

fn json_result(v: &Value, is_error: bool) -> Value {
    text_result(&serde_json::to_string_pretty(v).unwrap_or_default(), is_error)
}

fn failure(g: &Gathered, wait: Duration) -> Option<Value> {
    match g {
        Gathered::NoDevice => Some(text_result(NO_DEVICE, true)),
        Gathered::Busy => Some(text_result("Too many tab requests are already waiting for this chat; wait for them, then call again.", true)),
        Gathered::Answers { answers, .. } if answers.is_empty() => Some(text_result(
            &format!("No device answered within {} s; nothing is known about its tabs, and any close may or may not have happened.", wait.as_secs()),
            true,
        )),
        Gathered::Answers { .. } => None,
    }
}

/// The `device` argument: absent, or a name `list_tabs` gave.
fn device_arg(args: &Value) -> Result<Option<String>, Value> {
    match &args["device"] {
        Value::Null => Ok(None),
        Value::String(d) if !d.trim().is_empty() && d.encode_utf16().count() <= MAX_DEVICE_ARG_CHARS => Ok(Some(d.trim().to_owned())),
        _ => Err(text_result("`device` must be a device id from list_tabs.", true)),
    }
}

fn named_device_missing(device: &str) -> Value {
    text_result(&format!("No device \"{device}\" has this chat open. Call list_tabs for the devices that do."), true)
}

pub(crate) async fn list(broker: &TabsBroker, session: &str, args: &Value) -> Value {
    let device = match device_arg(args) {
        Ok(d) => d,
        Err(e) => return e,
    };
    let wait = broker.waits.0;
    let g = broker.request(session, &json!({"op": "list"}), device.as_deref(), wait).await;
    if let (Some(d), Gathered::NoDevice) = (&device, &g) {
        return named_device_missing(d);
    }
    if let Some(e) = failure(&g, wait) {
        return e;
    }
    let Gathered::Answers { answers, silent } = g else { unreachable!() };
    let mut devices = Vec::new();
    let mut total = 0;
    for (device, v) in &answers {
        if v["ok"] != true {
            devices.push(device_error(device, v));
            continue;
        }
        let mut out = device_info(device, v);
        if let Some(p) = cut(&v["currentProject"], MAX_FIELD_CHARS) {
            out.insert("currentProject".into(), json!(p));
        }
        let tabs: Vec<Value> = v["tabs"].as_array().map(|a| a.iter().filter_map(tab_entry).take(MAX_TABS_PER_DEVICE).collect()).unwrap_or_default();
        total += tabs.len();
        out.insert("tabs".into(), json!(tabs));
        if let Some(t) = cut(&v["truncated"], MAX_FIELD_CHARS) {
            out.insert("truncated".into(), json!(t));
        }
        devices.push(Value::Object(out));
    }
    let mut result = json!({
        "summary": format!("{} open on {}.", plural(total, "tab"), plural(answers.len(), "device")),
        "devices": devices,
    });
    if !silent.is_empty() {
        result["unanswered"] = json!(silent);
    }
    json_result(&result, false)
}

/// The tab ids to close: 1 to 50 distinct non-blank strings.
fn tab_ids(args: &Value) -> Result<Vec<String>, Value> {
    let refuse = || text_result(&format!("`tabIds` must be a list of 1 to {MAX_CLOSE_IDS} tab ids from list_tabs."), true);
    let list = args["tabIds"].as_array().filter(|a| !a.is_empty() && a.len() <= MAX_CLOSE_IDS).ok_or_else(refuse)?;
    let mut ids: Vec<String> = Vec::new();
    for v in list {
        let id = v.as_str().map(str::trim).filter(|s| !s.is_empty() && s.encode_utf16().count() <= MAX_ID_CHARS).ok_or_else(refuse)?;
        if !ids.iter().any(|i| i == id) {
            ids.push(id.to_owned());
        }
    }
    Ok(ids)
}

/// What the device must know and cannot see itself.
#[derive(Default)]
pub(crate) struct CloseContext {
    pub busy_terminals: Vec<String>,
    pub drafts: Vec<String>,
}

pub(crate) async fn close(broker: &TabsBroker, session: &str, args: &Value, ctx: CloseContext) -> Value {
    let ids = match tab_ids(args) {
        Ok(ids) => ids,
        Err(e) => return e,
    };
    let device = match device_arg(args) {
        Ok(d) => d,
        Err(e) => return e,
    };
    let body = json!({"op": "close", "tabIds": ids, "busyTerminals": ctx.busy_terminals, "drafts": ctx.drafts});
    let wait = broker.waits.1;
    let g = broker.request(session, &body, device.as_deref(), wait).await;
    if let (Some(d), Gathered::NoDevice) = (&device, &g) {
        return named_device_missing(d);
    }
    if let Some(e) = failure(&g, wait) {
        return e;
    }
    let Gathered::Answers { answers, silent } = g else { unreachable!() };
    // Per device, what it did with each id.
    let mut said: Vec<(String, HashMap<String, (String, Option<String>)>)> = Vec::new();
    let mut errors = Vec::new();
    for (device, v) in &answers {
        if v["ok"] != true {
            errors.push(device_error(device, v));
            continue;
        }
        let mut per = HashMap::new();
        for r in v["results"].as_array().into_iter().flatten() {
            let (Some(id), Some(outcome)) = (r["tabId"].as_str(), r["outcome"].as_str().filter(|o| matches!(*o, "closed" | "skipped" | "not_found"))) else { continue };
            per.insert(id.to_owned(), (outcome.to_owned(), cut(&r["reason"], MAX_FIELD_CHARS).filter(|s| !s.trim().is_empty())));
        }
        said.push((device.clone(), per));
    }
    let (mut closed, mut skipped, mut missing) = (0, 0, 0);
    let mut results = Vec::new();
    for id in &ids {
        let with = |outcome: &str| -> Vec<(&String, Option<String>)> {
            said.iter().filter_map(|(d, per)| per.get(id).filter(|(o, _)| o == outcome).map(|(_, r)| (d, r.clone()))).collect()
        };
        let (shut, held) = (with("closed"), with("skipped"));
        let mut entry = json!({"tabId": id});
        if !shut.is_empty() {
            closed += 1;
            entry["outcome"] = json!("closed");
            entry["devices"] = json!(shut.iter().map(|(d, _)| d).collect::<Vec<_>>());
        } else if let Some((d, reason)) = held.first() {
            skipped += 1;
            entry["outcome"] = json!("skipped");
            entry["reason"] = json!(reason.clone().unwrap_or_else(|| "The device kept it open.".into()));
            entry["device"] = json!(d);
        } else {
            missing += 1;
            entry["outcome"] = json!("not_found");
        }
        results.push(entry);
    }
    let mut summary = format!("Closed {}", plural(closed, "tab"));
    if skipped > 0 {
        summary.push_str(&format!(", skipped {skipped}"));
    }
    if missing > 0 {
        summary.push_str(&format!(", {missing} not found"));
    }
    summary.push('.');
    let mut result = json!({"summary": summary, "results": results});
    if !errors.is_empty() {
        result["deviceErrors"] = json!(errors);
    }
    if !silent.is_empty() {
        result["unanswered"] = json!(silent);
        result["note"] = json!("Some devices did not answer in time: a tab they hold may still be open, or may have closed.");
    }
    json_result(&result, false)
}

/// The chats whose draft is stored with something in it: closing their tab would leave it behind, unseen.
fn stored_drafts(db: &rusqlite::Connection) -> Result<Vec<String>, Failure> {
    let mut q = db.prepare(
        "SELECT session_id FROM chat_drafts WHERE trim(content)<>'' OR (attachments NOT IN ('','[]')) OR voice IS NOT NULL ORDER BY updated_at DESC LIMIT ?1",
    )?;
    let ids = q.query_map([MAX_DRAFTS_SENT as i64], |r| r.get::<_, String>(0))?.collect::<Result<Vec<_>, _>>()?;
    Ok(ids)
}

pub(super) async fn call(s: &Server, session: &str, tool: &str, args: &Value) -> Result<Value, Failure> {
    if tool == "list_tabs" {
        return Ok(list(tabs_broker(), session, args).await);
    }
    let drafts = api::db(s.clone(), |db| stored_drafts(db)).await?;
    let ctx = CloseContext { busy_terminals: s.terminals.busy_ids(), drafts };
    Ok(close(tabs_broker(), session, args, ctx).await)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    type Sent = Arc<Mutex<Vec<(String, Value, Option<String>)>>>;
    struct Rig {
        broker: Arc<TabsBroker>,
        sent: Sent,
    }
    /// A broker whose delivery reaches the `devices` named (socket ids 1, 2, …), or the one a call names.
    fn rig(devices: &[&str]) -> Rig {
        let broker = Arc::new(TabsBroker::with_waits(Duration::from_millis(1_000), Duration::from_millis(1_000)));
        let sent: Sent = Default::default();
        let log = sent.clone();
        let names: Vec<String> = devices.iter().map(|d| d.to_string()).collect();
        broker.set_delivery(
            Some(Arc::new(move |s, frame, device| {
                log.lock().unwrap().push((s.to_owned(), frame.clone(), device.map(str::to_owned)));
                names
                    .iter()
                    .enumerate()
                    .filter(|(_, n)| device.is_none_or(|d| d == n.as_str()))
                    .map(|(i, n)| Reached { socket: i as u64 + 1, device: n.clone() })
                    .collect()
            })),
            None,
        );
        Rig { broker, sent }
    }
    async fn sent_at_least(r: &Rig, n: usize) -> Value {
        for _ in 0..500 {
            if let Some(f) = r.sent.lock().unwrap().get(n - 1) {
                return f.1.clone();
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        panic!("the request was never delivered");
    }
    fn text(v: &Value) -> (bool, String) {
        (v["isError"] == true, v["content"][0]["text"].as_str().unwrap().to_owned())
    }
    fn body(v: &Value) -> Value {
        serde_json::from_str(&text(v).1).unwrap()
    }
    fn listed(id: &str, tabs: Value) -> Value {
        json!({"type": "tabs_result", "requestId": id, "ok": true, "device": {"label": "Firefox on Linux", "layout": "desktop"}, "currentProject": "demo", "tabs": tabs})
    }
    fn closed(id: &str, results: Value) -> Value {
        json!({"type": "tabs_result", "requestId": id, "ok": true, "results": results})
    }

    #[tokio::test]
    async fn lists_the_tabs_of_every_device_showing_the_chat() {
        let r = rig(&["laptop", "phone"]);
        let b = r.broker.clone();
        let call = tokio::spawn(async move { list(&b, "s1", &json!({})).await });
        let frame = sent_at_least(&r, 1).await;
        assert_eq!((frame["type"].clone(), frame["op"].clone()), (json!("tabs_request"), json!("list")));
        let id = frame["requestId"].as_str().unwrap().to_owned();
        assert_eq!(id.len(), 16);
        let tabs = json!([
            {"id": "editor:a", "type": "editor", "title": "a.rs", "project": "demo", "active": true, "focused": true, "area": "grid", "path": "src/a.rs", "secret": "x"},
            {"id": "chat:1", "type": "chat", "title": "Fix it\nnow", "project": "demo", "active": false, "sessionId": "s1", "thisChat": true},
            {"type": "editor", "title": "no id: dropped"}
        ]);
        assert!(!r.broker.answer("other-session", 1, &listed(&id, tabs.clone())), "another session's socket cannot answer");
        assert!(r.broker.answer("s1", 1, &listed(&id, tabs.clone())));
        assert!(!r.broker.answer("s1", 1, &listed(&id, tabs.clone())), "one answer per device");
        assert!(!r.broker.answer("s1", 9, &listed(&id, tabs.clone())), "a socket it was not offered to");
        assert!(r.broker.answer("s1", 2, &listed(&id, json!([]))));
        let out = call.await.unwrap();
        assert!(!text(&out).0);
        let got = body(&out);
        assert_eq!(got["summary"], "2 tabs open on 2 devices.");
        assert_eq!(got["devices"][0]["device"], "laptop");
        assert_eq!(got["devices"][0]["label"], "Firefox on Linux");
        assert_eq!(got["devices"][0]["currentProject"], "demo");
        assert_eq!(
            got["devices"][0]["tabs"][0],
            json!({"id": "editor:a", "type": "editor", "title": "a.rs", "project": "demo", "active": true, "focused": true, "area": "grid", "path": "src/a.rs"})
        );
        assert_eq!(got["devices"][0]["tabs"][1]["title"], "Fix it now");
        assert_eq!(got["devices"][0]["tabs"][1]["sessionId"], "s1");
        assert_eq!(got["devices"][0]["tabs"][1]["thisChat"], true);
        assert_eq!(got["devices"][0]["tabs"].as_array().unwrap().len(), 2);
        assert_eq!(got["devices"][1]["tabs"], json!([]));
        assert!(got.get("unanswered").is_none());
        assert!(!r.broker.owns(&id), "nothing is left waiting");
    }

    #[tokio::test]
    async fn no_device_answers_at_once_and_a_named_device_that_is_not_there_says_so() {
        let r = rig(&[]);
        let started = std::time::Instant::now();
        let out = list(&r.broker, "s1", &json!({})).await;
        assert_eq!(text(&out), (true, NO_DEVICE.to_owned()));
        let out = close(&r.broker, "s1", &json!({"tabIds": ["a"]}), CloseContext::default()).await;
        assert_eq!(text(&out), (true, NO_DEVICE.to_owned()));
        assert!(started.elapsed() < Duration::from_secs(1), "no device never waits");
        let r = rig(&["laptop"]);
        let out = list(&r.broker, "s1", &json!({"device": "phone"})).await;
        assert!(text(&out).0);
        assert!(text(&out).1.contains("No device \"phone\""), "{}", text(&out).1);
        assert_eq!(r.sent.lock().unwrap()[0].2.as_deref(), Some("phone"), "the name is handed to the delivery");
    }

    #[tokio::test]
    async fn a_silent_device_is_named_and_one_that_never_answers_ends_in_a_timeout() {
        let r = rig(&["laptop", "phone"]);
        let b = r.broker.clone();
        let call = tokio::spawn(async move { list(&b, "s1", &json!({})).await });
        let frame = sent_at_least(&r, 1).await;
        let id = frame["requestId"].as_str().unwrap().to_owned();
        assert!(r.broker.answer("s1", 2, &listed(&id, json!([{"id": "t", "type": "chat", "title": "x"}]))));
        let out = call.await.unwrap();
        let got = body(&out);
        assert_eq!(got["unanswered"], json!(["laptop"]));
        assert_eq!(got["devices"][0]["device"], "phone");
        assert!(!r.broker.owns(&id));

        let b = r.broker.clone();
        let call = tokio::spawn(async move { close(&b, "s1", &json!({"tabIds": ["t"]}), CloseContext::default()).await });
        sent_at_least(&r, 2).await;
        let out = call.await.unwrap();
        assert_eq!(text(&out), (true, "No device answered within 1 s; nothing is known about its tabs, and any close may or may not have happened.".to_owned()));
    }

    #[tokio::test]
    async fn closes_skips_with_a_reason_and_reports_what_no_device_had() {
        let r = rig(&["laptop", "phone"]);
        let b = r.broker.clone();
        let ctx = CloseContext { busy_terminals: vec!["term-1".into()], drafts: vec!["chat-9".into()] };
        let call = tokio::spawn(async move { close(&b, "s1", &json!({"tabIds": ["a", "b", "c", "a", "d"]}), ctx).await });
        let frame = sent_at_least(&r, 1).await;
        assert_eq!(frame["op"], "close");
        assert_eq!(frame["tabIds"], json!(["a", "b", "c", "d"]), "each id once");
        assert_eq!(frame["busyTerminals"], json!(["term-1"]));
        assert_eq!(frame["drafts"], json!(["chat-9"]));
        let id = frame["requestId"].as_str().unwrap().to_owned();
        r.broker.answer(
            "s1",
            1,
            &closed(&id, json!([
                {"tabId": "a", "outcome": "closed"},
                {"tabId": "b", "outcome": "skipped", "reason": "A command is running in this terminal."},
                {"tabId": "c", "outcome": "not_found"},
                {"tabId": "d", "outcome": "not_found"}
            ])),
        );
        r.broker.answer(
            "s1",
            2,
            &closed(&id, json!([
                {"tabId": "a", "outcome": "not_found"},
                {"tabId": "b", "outcome": "not_found"},
                {"tabId": "c", "outcome": "not_found"},
                {"tabId": "d", "outcome": "closed"}
            ])),
        );
        let out = call.await.unwrap();
        assert!(!text(&out).0);
        let got = body(&out);
        assert_eq!(got["summary"], "Closed 2 tabs, skipped 1, 1 not found.");
        assert_eq!(
            got["results"],
            json!([
                {"tabId": "a", "outcome": "closed", "devices": ["laptop"]},
                {"tabId": "b", "outcome": "skipped", "reason": "A command is running in this terminal.", "device": "laptop"},
                {"tabId": "c", "outcome": "not_found"},
                {"tabId": "d", "outcome": "closed", "devices": ["phone"]}
            ])
        );
    }

    #[tokio::test]
    async fn bad_arguments_are_refused_before_any_device_is_asked() {
        let r = rig(&["laptop"]);
        for args in [json!({}), json!({"tabIds": []}), json!({"tabIds": ["  "]}), json!({"tabIds": [1]}), json!({"tabIds": vec!["x"; 51]})] {
            let out = close(&r.broker, "s1", &args, CloseContext::default()).await;
            assert!(text(&out).1.starts_with("`tabIds` must be"), "{args}");
        }
        let out = close(&r.broker, "s1", &json!({"tabIds": ["a"], "device": 3}), CloseContext::default()).await;
        assert_eq!(text(&out), (true, "`device` must be a device id from list_tabs.".to_owned()));
        assert!(r.sent.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_device_that_refuses_is_reported_and_a_session_is_held_to_two_calls_at_once() {
        let r = rig(&["laptop"]);
        let b = r.broker.clone();
        let first = tokio::spawn(async move { list(&b, "s1", &json!({})).await });
        let frame = sent_at_least(&r, 1).await;
        let b = r.broker.clone();
        let second = tokio::spawn(async move { list(&b, "s1", &json!({})).await });
        let frame2 = sent_at_least(&r, 2).await;
        let out = list(&r.broker, "s1", &json!({})).await;
        assert!(text(&out).1.starts_with("Too many tab requests"));
        let id = frame["requestId"].as_str().unwrap();
        r.broker.answer("s1", 1, &json!({"type": "tabs_result", "requestId": id, "ok": false, "error": "This chat is a PPM Assistant session."}));
        assert_eq!(body(&first.await.unwrap())["devices"][0], json!({"device": "laptop", "error": "This chat is a PPM Assistant session."}));
        r.broker.answer("s1", 1, &listed(frame2["requestId"].as_str().unwrap(), json!([])));
        assert_eq!(body(&second.await.unwrap())["summary"], "0 tabs open on 1 device.");
    }

    #[tokio::test]
    async fn an_answer_that_arrives_while_the_delivery_is_still_running_is_kept() {
        let broker = Arc::new(TabsBroker::default());
        let inner = broker.clone();
        let calls = Arc::new(AtomicUsize::new(0));
        let n = calls.clone();
        broker.set_delivery(
            Some(Arc::new(move |_, frame, _| {
                n.fetch_add(1, Ordering::SeqCst);
                // The device answers before the delivery has returned which sockets it reached.
                assert!(inner.answer("s1", 7, &listed(frame["requestId"].as_str().unwrap(), json!([]))));
                vec![Reached { socket: 7, device: "fast".into() }]
            })),
            None,
        );
        let out = tokio::time::timeout(Duration::from_secs(1), list(&broker, "s1", &json!({}))).await.expect("it does not wait for the timeout");
        assert_eq!(body(&out)["devices"][0]["device"], "fast");
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn follows_a_session_its_provider_renamed() {
        let r = rig(&["laptop"]);
        let deliver = r.broker.delivery.lock().unwrap().clone();
        r.broker.set_delivery(deliver, Some(Arc::new(|s| if s == "ppm-id" { "thread-id".into() } else { s.to_owned() })));
        let b = r.broker.clone();
        let call = tokio::spawn(async move { list(&b, "ppm-id", &json!({})).await });
        let frame = sent_at_least(&r, 1).await;
        assert_eq!(r.sent.lock().unwrap()[0].0, "thread-id");
        assert!(r.broker.answer("ppm-id", 1, &listed(frame["requestId"].as_str().unwrap(), json!([]))), "either name is the same chat");
        call.await.unwrap();
    }

    #[tokio::test]
    async fn a_call_dropped_while_it_waits_leaves_nothing_behind() {
        let r = rig(&["laptop"]);
        let b = r.broker.clone();
        let call = tokio::spawn(async move { list(&b, "s1", &json!({})).await });
        let frame = sent_at_least(&r, 1).await;
        let id = frame["requestId"].as_str().unwrap().to_owned();
        assert!(r.broker.owns(&id));
        call.abort();
        let _ = call.await;
        assert!(!r.broker.owns(&id), "an aborted call's entry is gone, so it does not hold the session's slots");
    }

    #[test]
    fn production_waits_are_short() {
        let b = TabsBroker::default();
        assert_eq!(b.waits, (Duration::from_secs(4), Duration::from_secs(6)));
    }

    #[test]
    fn a_device_answer_is_checked_before_it_reaches_a_call() {
        let id = "AbCdEfGhIjKlMnOp";
        assert!(parse_tabs_result(&json!({"type": "tabs_result", "requestId": id, "ok": true, "tabs": []})).is_some());
        for bad in [
            json!(null),
            json!({"type": "tab_open_result", "requestId": id, "ok": true}),
            json!({"type": "tabs_result", "requestId": "short", "ok": true}),
            json!({"type": "tabs_result", "requestId": id}),
            json!({"type": "tabs_result", "requestId": id, "ok": true, "tabs": ["x".repeat(MAX_RESULT_CHARS)]}),
        ] {
            assert!(parse_tabs_result(&bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn only_drafts_with_something_in_them_hold_a_tab_open() {
        let db = rusqlite::Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE chat_drafts(project_path TEXT, session_id TEXT, content TEXT, attachments TEXT, voice TEXT, updated_at TEXT);
             INSERT INTO chat_drafts VALUES('/p','typed','hello','[]',NULL,'2026-12-08 01:00:00'),
               ('/p','blank','  ','[]',NULL,'2026-12-08 02:00:00'),
               ('/p','file','','[{\"name\":\"a\",\"path\":\"/a\"}]',NULL,'2026-12-08 03:00:00'),
               ('/p','voice','','[]','{\"id\":1}','2026-12-08 04:00:00'),
               ('/p','__new__:chat:x','draft','[]',NULL,'2026-12-08 05:00:00');",
        )
        .unwrap();
        assert_eq!(stored_drafts(&db).unwrap(), vec!["__new__:chat:x", "voice", "file", "typed"]);
    }
}
