//! The `/ws/global` agent-transcript protocol (`src/shared/agent-transcript-protocol.ts`,
//! `src/services/agent-transcript/`): an Agent card's or teammate's work session streamed live, and the
//! running-agents feed behind the Activity chip.
//!
//! The reference keeps one hub per session shared by every socket; here each socket owns its
//! subscriptions and reads its own files (the frames are the same). The server-wide caps are counted by
//! [`Slot`]s, given back on drop, so a socket that closes, errors or panics frees its share.
mod activity;
mod ownership;
mod sources;
pub(crate) mod tail;

pub(crate) use ownership::Ctx;
use ownership::{assert_session_in_project, Owned};
use serde_json::{json, Map, Value};
use sources::Source;
use std::{
    panic::{catch_unwind, AssertUnwindSafe},
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
};
use tail::{FileTail, Tagged};

const MAX_SUBS_PER_CLIENT: usize = 8;
const MAX_SUBS_PER_SERVER: usize = 64;
const LIVE_TICK_MS: f64 = 250.0;
const IDLE_TICK_MS: f64 = 2000.0;
const IDLE_AFTER_MS: f64 = 30_000.0;
const ACTIVITY_TICK_MS: f64 = 3000.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Provider {
    Claude,
    Codex,
    Antigravity,
}

impl Provider {
    fn parse(v: &Value) -> Option<Self> {
        match v.as_str()? {
            "claude" => Some(Self::Claude),
            "codex" => Some(Self::Codex),
            "antigravity" => Some(Self::Antigravity),
            _ => None,
        }
    }
}

pub(super) fn now_ms() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as f64)
        .unwrap_or(0.0)
}

static TRANSCRIPT_SUBS: AtomicUsize = AtomicUsize::new(0);
static ACTIVITY_SUBS: AtomicUsize = AtomicUsize::new(0);

/// One subscription's share of a server-wide cap, given back when it is dropped.
struct Slot(&'static AtomicUsize);

impl Slot {
    fn take(counter: &'static AtomicUsize) -> Option<Self> {
        counter
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| (n < MAX_SUBS_PER_SERVER).then_some(n + 1))
            .ok()
            .map(|_| Self(counter))
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

struct TranscriptSub {
    sub_id: String,
    owned: Arc<Owned>,
    source: Source,
    files: Vec<FileTail>,
    next_tick_at: f64,
    _slot: Slot,
}

struct ActivitySub {
    sub_id: String,
    owned: Arc<Owned>,
    _slot: Slot,
}

/// One socket's subscriptions.
#[derive(Default)]
pub(crate) struct Subs {
    transcripts: Vec<TranscriptSub>,
    activity: Vec<ActivitySub>,
    /// When each session's running list is next pushed (`(providerId, sessionId)` → time).
    activity_due: Vec<((Provider, String), f64)>,
}

impl Subs {
    pub(crate) fn is_empty(&self) -> bool {
        self.transcripts.is_empty() && self.activity.is_empty()
    }

    fn remove_transcript(&mut self, sub_id: &str) {
        self.transcripts.retain(|s| s.sub_id != sub_id);
    }

    fn remove_activity(&mut self, sub_id: &str) {
        self.activity.retain(|s| s.sub_id != sub_id);
        let activity = &self.activity;
        self.activity_due.retain(|(key, _)| {
            activity.iter().any(|a| a.owned.provider == key.0 && a.owned.session_id == key.1)
        });
    }
}

fn error_frame(sub_id: &str, code: &str) -> String {
    json!({"type":"agent-transcript:error","subId":sub_id,"code":code}).to_string()
}

/// JavaScript's `String(value)` for the few field shapes a client can send.
fn js_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => "null".into(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => match n.as_f64() {
            Some(f) if f.fract() == 0.0 && f.abs() < 1e21 => format!("{}", f as i64),
            _ => n.to_string(),
        },
        Value::Array(_) | Value::Object(_) => "[object Object]".into(),
    }
}

fn field(v: &Value, key: &str) -> String {
    v.get(key).map(js_string).unwrap_or_else(|| "undefined".into())
}

fn is_idle(sub: &TranscriptSub, now: f64) -> bool {
    if sub.files.is_empty() {
        return false;
    }
    let latest = sub.files.iter().map(|f| f.last_growth_at).fold(0.0, f64::max);
    now - latest >= IDLE_AFTER_MS
}

fn next_cadence(sub: &TranscriptSub, now: f64, more: bool) -> f64 {
    now + if more || !is_idle(sub, now) { LIVE_TICK_MS } else { IDLE_TICK_MS }
}

/// TS `readSubscription`: one read across every file, plus any new member of a Claude card's group
/// (a grandchild spawned after subscribe). A reset in any file re-derives every file from byte 0.
fn read_subscription(sub: &mut TranscriptSub, now: f64) -> (Vec<Tagged>, bool, bool) {
    if sub.owned.provider == Provider::Claude && matches!(sub.source, Source::Card { .. }) {
        if let Ok(refs) = sources::resolve(&sub.owned, &sub.source) {
            for r in refs {
                if !sub.files.iter().any(|f| f.r.key == r.key) {
                    sub.files.push(FileTail::new(r, 0, now));
                }
            }
        }
    }
    let mut results: Vec<tail::Processed> = sub.files.iter_mut().map(|f| tail::process(f, now)).collect();
    let reset = results.iter().any(|r| r.reset);
    if reset {
        for f in sub.files.iter_mut() {
            *f = FileTail::new(f.r.clone(), 0, now);
        }
        results = sub.files.iter_mut().map(|f| tail::process(f, now)).collect();
    }
    if matches!(sub.owned.provider, Provider::Codex | Provider::Antigravity) && matches!(sub.source, Source::Card { .. }) {
        // Threads this read found spawned join the stream, each through the same descendant check a card gets.
        let links: Vec<String> = results.iter().flat_map(|r| r.links.iter().cloned()).collect();
        for thread in links {
            if sub.files.iter().any(|f| f.r.key == thread) {
                continue;
            }
            let Some(r) = sources::descendant_file(&sub.owned, &thread) else { continue };
            let mut f = FileTail::new(r, 0, now);
            results.push(tail::process(&mut f, now));
            sub.files.push(f);
        }
    }
    let more = results.iter().any(|r| r.more);
    let items = results.into_iter().flat_map(|r| r.items).collect();
    (items, reset, more)
}

/// TS `pushUpdate`: the subscription's backlog as paged frames, each page's cursor exactly what that
/// page delivered. `always` answers a subscribe even when there is nothing to send.
fn push_update(sub: &mut TranscriptSub, now: f64, always: bool) -> (Vec<String>, bool) {
    let pre_cursor = tail::cursor_of(&sub.files);
    let (items, reset, more) = read_subscription(sub, now);
    let mut pages = tail::paginate(items);
    if pages.is_empty() {
        if !reset && !always && !more {
            return (Vec::new(), false);
        }
        pages.push(Vec::new());
    }
    let running = !is_idle(sub, now);
    let mut cursor: Map<String, Value> = if reset { Map::new() } else { pre_cursor };
    let last = pages.len() - 1;
    let frames = pages
        .into_iter()
        .enumerate()
        .map(|(i, page)| {
            let mut events = Vec::with_capacity(page.len());
            for item in page {
                cursor.insert(item.file_key, json!(item.consumed));
                events.push(item.envelope);
            }
            let mut msg = json!({
                "type": "agent-transcript:events",
                "subId": sub.sub_id,
                "events": events,
                "cursor": cursor.clone(),
                "available": true,
                "running": running,
            });
            if i < last || more {
                msg["more"] = json!(true);
            }
            if reset && i == 0 {
                msg["reset"] = json!(true);
            }
            msg.to_string()
        })
        .collect();
    (frames, more)
}

/// `pushUpdate` with any panic in the read caught, as the reference's `safePushUpdate` catches a throw:
/// only that subscription is lost.
fn safe_push(sub: &mut TranscriptSub, now: f64, always: bool) -> Option<(Vec<String>, bool)> {
    match catch_unwind(AssertUnwindSafe(|| push_update(sub, now, always))) {
        Ok(out) => Some(out),
        Err(_) => {
            log_warn!("agent-transcript", "subId={} read failed", sub.sub_id);
            None
        }
    }
}

fn activity_frame(sub_id: &str, running: &[Value]) -> String {
    json!({"type":"agent-activity","subId":sub_id,"running":running}).to_string()
}

fn running_of(owned: &Owned, now: f64) -> Option<Vec<Value>> {
    catch_unwind(AssertUnwindSafe(|| activity::running(owned, now))).ok()
}

/// What a subscribe needs from the server before touching files: the project's folder.
pub(crate) struct SubscribeAsk {
    msg: Value,
    pub(crate) project_name: String,
    pub(crate) session_id: String,
}

/// First, synchronous half of a message: validation that needs nothing. `Err(frames)` is the whole answer;
/// `Ok(Some(ask))` needs the project's folder looked up, then [`subscribe`].
pub(crate) fn message(subs: &mut Subs, msg: &Value) -> Result<Option<SubscribeAsk>, Vec<String>> {
    let kind = msg["type"].as_str().unwrap_or("");
    match kind {
        "agent-transcript:unsubscribe" => {
            if let Some(id) = msg["subId"].as_str() {
                subs.remove_transcript(id);
            }
            Err(Vec::new())
        }
        "agent-activity:unsubscribe" => {
            if let Some(id) = msg["subId"].as_str() {
                subs.remove_activity(id);
            }
            Err(Vec::new())
        }
        "agent-transcript:subscribe" | "agent-activity:subscribe" => {
            let Some(sub_id) = msg["subId"].as_str().filter(|s| !s.is_empty()) else {
                return Err(Vec::new());
            };
            let source_ok = kind == "agent-activity:subscribe"
                || (msg["source"].is_object() && matches!(msg["source"]["kind"].as_str(), Some("card" | "member")));
            if !msg["projectName"].is_string()
                || Provider::parse(&msg["providerId"]).is_none()
                || !msg["sessionId"].is_string()
                || !source_ok
            {
                return Err(vec![error_frame(sub_id, "bad_request")]);
            }
            Ok(Some(SubscribeAsk {
                project_name: msg["projectName"].as_str().unwrap_or("").to_owned(),
                session_id: msg["sessionId"].as_str().unwrap_or("").to_owned(),
                msg: msg.clone(),
            }))
        }
        _ => Err(Vec::new()),
    }
}

/// Second half of a subscribe, with the project's folder (`None`: no such project). Blocking: run it off
/// the async threads.
pub(crate) fn subscribe(subs: &mut Subs, ask: SubscribeAsk, project_path: Option<String>, ctx: Ctx) -> Vec<String> {
    let msg = ask.msg;
    let transcript = msg["type"] == "agent-transcript:subscribe";
    let sub_id = msg["subId"].as_str().unwrap_or("").to_owned();
    let Some(project_path) = project_path else {
        return vec![error_frame(&sub_id, "not_found")];
    };
    // Replacing a subscription costs nothing against the caps: drop the old one first.
    if transcript {
        subs.remove_transcript(&sub_id);
    } else {
        subs.remove_activity(&sub_id);
    }
    let count = if transcript { subs.transcripts.len() } else { subs.activity.len() };
    if count >= MAX_SUBS_PER_CLIENT {
        return vec![error_frame(&sub_id, "limit")];
    }
    let Some(slot) = Slot::take(if transcript { &TRANSCRIPT_SUBS } else { &ACTIVITY_SUBS }) else {
        return vec![error_frame(&sub_id, "limit")];
    };
    let provider = Provider::parse(&msg["providerId"]).unwrap_or(Provider::Claude);
    let session_id = msg["sessionId"].as_str().unwrap_or("");
    let owned = match assert_session_in_project(provider, session_id, &project_path, &ctx) {
        Ok(o) => Arc::new(o),
        Err(e) => return vec![error_frame(&sub_id, e.code())],
    };
    let now = now_ms();
    if !transcript {
        let key = (owned.provider, owned.session_id.clone());
        if !subs.activity_due.iter().any(|(k, _)| *k == key) {
            subs.activity_due.push((key, now + ACTIVITY_TICK_MS));
        }
        let frames = match running_of(&owned, now) {
            Some(running) => vec![activity_frame(&sub_id, &running)],
            None => Vec::new(),
        };
        subs.activity.push(ActivitySub { sub_id, owned, _slot: slot });
        return frames;
    }

    let source_v = &msg["source"];
    let source = if source_v["kind"] == "member" {
        Source::Member { team: field(source_v, "teamName"), member: field(source_v, "memberName") }
    } else {
        Source::Card { card_id: field(source_v, "cardId") }
    };
    let refs = match sources::resolve(&owned, &source) {
        Ok(refs) => refs,
        Err(e) => return vec![error_frame(&sub_id, e.code())],
    };
    let cursor = &msg["cursor"];
    let start_at = |r: &tail::FileRef| tail::sanitize_offset(cursor.get(&r.key), tail::size_of(&r.path).unwrap_or(0));
    let mut files: Vec<FileTail> = refs.into_iter().map(|r| { let start = start_at(&r); FileTail::new(r, start, now) }).collect();
    // A Codex or Antigravity cursor can name descendants an earlier subscription found live; each is checked again, never trusted.
    if matches!(owned.provider, Provider::Codex | Provider::Antigravity) && matches!(source, Source::Card { .. }) {
        for key in cursor.as_object().map(|m| m.keys().cloned().collect::<Vec<_>>()).unwrap_or_default() {
            if files.iter().any(|f| f.r.key == key) || !sources::is_thread_key(&key) {
                continue;
            }
            let Some(r) = sources::descendant_file(&owned, &key) else { continue };
            let start = start_at(&r);
            files.push(FileTail::new(r, start, now));
        }
    }
    let mut sub = TranscriptSub { sub_id, owned, source, files, next_tick_at: now + LIVE_TICK_MS, _slot: slot };
    let Some((frames, more)) = safe_push(&mut sub, now, true) else {
        return vec![error_frame(&sub.sub_id, "bad_request")];
    };
    sub.next_tick_at = next_cadence(&sub, now, more);
    subs.transcripts.push(sub);
    frames
}

/// One 250 ms wake: push the transcript subscriptions whose cadence is due, and each session's running
/// list every 3 s. Blocking: run it off the async threads.
pub(crate) fn tick(subs: &mut Subs) -> Vec<String> {
    let now = now_ms();
    let mut frames = Vec::new();
    let mut failed = Vec::new();
    for sub in subs.transcripts.iter_mut() {
        if now < sub.next_tick_at {
            continue;
        }
        match safe_push(sub, now, false) {
            Some((out, more)) => {
                frames.extend(out);
                sub.next_tick_at = next_cadence(sub, now, more);
            }
            None => {
                frames.push(error_frame(&sub.sub_id, "bad_request"));
                failed.push(sub.sub_id.clone());
            }
        }
    }
    for id in failed {
        subs.remove_transcript(&id);
    }
    for (key, due) in subs.activity_due.iter_mut() {
        if now < *due {
            continue;
        }
        *due = now + ACTIVITY_TICK_MS;
        let mut targets = subs.activity.iter().filter(|a| a.owned.provider == key.0 && a.owned.session_id == key.1);
        let Some(first) = targets.next() else { continue };
        let Some(running) = running_of(&first.owned, now) else {
            log_warn!("agent-activity", "session={} tick failed", key.1);
            continue;
        };
        frames.push(activity_frame(&first.sub_id, &running));
        for a in targets {
            frames.push(activity_frame(&a.sub_id, &running));
        }
    }
    frames
}

#[cfg(test)]
mod tests;
