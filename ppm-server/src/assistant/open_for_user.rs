//! `open_for_user` (ppm-sessions, TS `open-for-user/` and `shared/open-for-user.ts`, 400dbbd78 … 3c3541dbc): a project's
//! manager chat opens a chat of its own project, or a file inside its own project, for the user — on the device the user
//! last answered or wrote to it from, never on every device. Answered from Telegram, the user gets a link in that Telegram
//! chat instead; with no recent device the call answers `no-device` and nothing opens.
//!
//! Deliberately narrow: no URL, no terminal, no folder, nothing of another project, and nothing is read back from the
//! screen. A file goes through the editor's own read rules (`tab_target.rs`, the PPM folder and `~/.cloudflared` refused)
//! and must resolve, links followed, inside the project. Only the current manager chat of a project has the tool;
//! ordinary chats and the PPM Assistant (which has `ui_open_tab`) do not.
//!
//! The request travels over the browser tab's `/ws/global` socket rather than a chat socket, because the user usually
//! answers a manager's card from the PPM Assistant, where no socket of the manager chat is open; the tab is named by the
//! same per-tab id chat sockets carry (`?clientId=`).
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicU64, Ordering},
        Mutex,
    },
    time::Duration,
};
use tokio::sync::{mpsc, oneshot};

pub(crate) const OPEN_FOR_USER_TOOL: &str = "open_for_user";
/// How long the device has to say it opened the tab.
pub(crate) const TIMEOUT: Duration = Duration::from_secs(10);
/// Calls a manager chat may make in a minute.
pub(crate) const PER_MINUTE: usize = 6;
/// How long after the user last answered or wrote to the manager the device they did it from still counts as "the device
/// the user is using". Past it the tool answers `no-device` rather than open a tab on a screen the user may have left.
pub(crate) const USER_DEVICE_FRESH_MS: i64 = 15 * 60_000;
pub(crate) const USER_OPEN_EVENT: &str = "user_open";
pub(crate) const USER_OPEN_RESULT_EVENT: &str = "user_open_result";
pub(crate) const NOT_A_MANAGER: &str = "Only a project's manager chat can open a tab for the user.";
/// What a manager chat is told while the user has the tool on (Settings → Tools), so it does not promise more.
pub(crate) const MANAGER_OPEN_FOR_USER_RULE: &str = "When the user asks you to open, show or bring up a chat or a file (\"mở chat đang làm cái này\", \"open that file\"), call `open_for_user` with the chat's session id (`chat`) or the file's path (`file`): it opens on the screen they last answered you from, or sends them a link if that was Telegram. Only this project's chats and files; no URLs, terminals or folders. If it answers `no-device`, tell them where it is instead.";

/// A per-tab id as chat sockets carry it (`chatClientIdFrom`): 8–64 letters, digits and dashes.
pub(crate) fn client_id_from(raw: Option<&str>) -> Option<String> {
    raw.filter(|s| (8..=64).contains(&s.len()) && s.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')).map(str::to_owned)
}

/// Where the user last spoke to a chat from.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum UserDevice {
    Browser { client_id: String, at: i64 },
    Telegram { chat_id: String, at: i64 },
}

impl UserDevice {
    fn at(&self) -> i64 {
        match self {
            Self::Browser { at, .. } | Self::Telegram { at, .. } => *at,
        }
    }
}

const MAX_SESSIONS: usize = 500;

/// Where the user last spoke to each chat from (`user-device-registry.ts`). Written when the user's own words reach a
/// chat — a message typed in it, an OK, a choice or a reply on one of its cards, an answer on its approval or question
/// card, in PPM or on Telegram — and read by `open_for_user`. Only the user's words move it: a schedule, another chat's
/// message or a wake turn leaves it as it was. Memory only: a restart forgets it. Keyed by the chat's canonical id.
#[derive(Default)]
pub(crate) struct UserDevices {
    devices: Mutex<HashMap<String, (u64, UserDevice)>>,
    order: AtomicU64,
}

impl UserDevices {
    pub(crate) fn note(&self, session: &str, device: UserDevice) {
        let seq = self.order.fetch_add(1, Ordering::Relaxed);
        let mut map = self.devices.lock().unwrap();
        map.insert(session.to_owned(), (seq, device));
        // The oldest entries go first: a long-lived server must not keep every chat ever answered.
        while map.len() > MAX_SESSIONS {
            let Some(oldest) = map.iter().min_by_key(|(_, (seq, _))| *seq).map(|(k, _)| k.clone()) else { break };
            map.remove(&oldest);
        }
    }

    pub(crate) fn forget(&self, session: &str) {
        self.devices.lock().unwrap().remove(session);
    }

    /// The user answered this chat's approval or question from a PPM tab: that tab when it sent its id, otherwise no
    /// device (an older tab cannot be reached, and must not leave an earlier device standing in for it).
    pub(crate) fn answered_from_tab(&self, session: &str, client_id: Option<&str>, at: i64) {
        match client_id {
            Some(id) => self.note(session, UserDevice::Browser { client_id: id.to_owned(), at }),
            None => self.forget(session),
        }
    }

    /// A chat socket sent the user's words or answered the chat's card. Only a person's tab counts: a loopback socket a
    /// program opened (a script schedule's `ai.chat`, the `ppm` CLI) carries an `origin` or is a non-viewer, and leaves
    /// the device as it was.
    pub(crate) fn from_chat_socket(&self, session: &str, client_id: Option<&str>, program: bool, at: i64) {
        if !program {
            self.answered_from_tab(session, client_id, at);
        }
    }

    /// Where a card answer came from (`deviceOfActor`): the PPM tab, or the Telegram chat; none when it names neither.
    pub(crate) fn note_actor(&self, session: &str, actor: &Value, at: i64) {
        let device = if actor["channel"] == "telegram" {
            actor["telegramChatId"].as_str().filter(|s| !s.is_empty()).map(|c| UserDevice::Telegram { chat_id: c.to_owned(), at })
        } else {
            client_id_from(actor["clientId"].as_str()).map(|client_id| UserDevice::Browser { client_id, at })
        };
        match device {
            Some(d) => self.note(session, d),
            None => self.forget(session),
        }
    }

    /// The device the user spoke from, while it is still recent.
    pub(crate) fn current(&self, session: &str, now: i64) -> Option<UserDevice> {
        let map = self.devices.lock().unwrap();
        let (_, device) = map.get(session)?;
        (now - device.at() <= USER_DEVICE_FRESH_MS).then(|| device.clone())
    }
}

struct GlobalClient {
    id: u64,
    client_id: String,
    token: Option<String>,
    tx: mpsc::UnboundedSender<String>,
}

/// The `/ws/global` sockets that named their tab (`?clientId=`), so a request meant for the device the user is at
/// reaches that tab alone (`sendToGlobalClient`). Never used for broadcasts.
#[derive(Default)]
pub(crate) struct GlobalClients {
    next: AtomicU64,
    sockets: Mutex<Vec<GlobalClient>>,
}

impl GlobalClients {
    pub(crate) fn register(&self, client_id: String, token: Option<String>, tx: mpsc::UnboundedSender<String>) -> u64 {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        self.sockets.lock().unwrap().push(GlobalClient { id, client_id, token, tx });
        id
    }

    pub(crate) fn unregister(&self, id: u64) {
        self.sockets.lock().unwrap().retain(|c| c.id != id);
    }

    /// Whether a tab with this id has a `/ws/global` socket open right now.
    pub(crate) fn is_live(&self, client_id: &str) -> bool {
        self.sockets.lock().unwrap().iter().any(|c| c.client_id == client_id && !c.tx.is_closed())
    }

    /// Sends to one socket of the tab (the last one it opened); how many it went to. A socket whose token has since been
    /// rotated gets nothing (`token_ok`): the request names a chat or a file of the user's.
    pub(crate) fn send_to(&self, client_id: &str, frame: &str, token_ok: &dyn Fn(Option<&str>) -> bool) -> usize {
        let sockets = self.sockets.lock().unwrap();
        for c in sockets.iter().rev().filter(|c| c.client_id == client_id && token_ok(c.token.as_deref())) {
            if c.tx.send(frame.to_owned()).is_ok() {
                return 1;
            }
        }
        0
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Outcome {
    Opened,
    Failed(String),
    NoDevice,
    Timeout,
}

/// One request on its way to a browser tab (`open-for-user-broker.ts`): settled by the first `user_open_result` naming it
/// from that same tab, or given up after [`TIMEOUT`]. An answer from another tab, or for a request no longer pending, is
/// dropped.
#[derive(Default)]
pub(crate) struct Broker {
    pending: Mutex<HashMap<String, (String, oneshot::Sender<Outcome>)>>,
}

impl Broker {
    /// Sends `request` to the tab and waits for its answer. `send` reports how many sockets it went to.
    pub(crate) async fn open(&self, client_id: &str, mut request: Value, timeout: Duration, send: impl FnOnce(&str) -> usize) -> Outcome {
        let request_id = uuid::Uuid::new_v4().to_string();
        request["requestId"] = json!(request_id);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().unwrap().insert(request_id.clone(), (client_id.to_owned(), tx));
        if send(&request.to_string()) == 0 {
            self.pending.lock().unwrap().remove(&request_id);
            return Outcome::NoDevice;
        }
        let outcome = tokio::time::timeout(timeout, rx).await;
        self.pending.lock().unwrap().remove(&request_id);
        match outcome {
            Ok(Ok(o)) => o,
            _ => Outcome::Timeout,
        }
    }

    /// A tab's answer; true when it settled a request that tab was sent.
    pub(crate) fn settle(&self, client_id: Option<&str>, result: &Value) -> bool {
        let Some((request_id, ok, error)) = parse_result(result) else { return false };
        let mut pending = self.pending.lock().unwrap();
        let mine = matches!((pending.get(&request_id), client_id), (Some((owner, _)), Some(c)) if owner == c);
        if !mine {
            return false;
        }
        let (_, tx) = pending.remove(&request_id).unwrap();
        let _ = tx.send(if ok { Outcome::Opened } else { Outcome::Failed(error.unwrap_or_else(|| "The tab could not be opened.".into())) });
        true
    }
}

/// A well-formed answer from a tab (`parseUserOpenResult`): its request, whether it opened, and why not.
fn parse_result(raw: &Value) -> Option<(String, bool, Option<String>)> {
    if raw["type"] != USER_OPEN_RESULT_EVENT {
        return None;
    }
    let id = raw["requestId"].as_str().filter(|s| (8..=64).contains(&s.len()) && s.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-'))?;
    let ok = raw["ok"].as_bool()?;
    let error = raw["error"].as_str().filter(|s| !s.is_empty()).map(|s| s.chars().take(300).collect());
    Some((id.to_owned(), ok, error))
}

/// A per-chat limit on calls over the last minute.
#[derive(Default)]
pub(crate) struct Limiter(Mutex<HashMap<String, Vec<i64>>>);

impl Limiter {
    pub(crate) fn take(&self, session: &str, now: i64) -> bool {
        let mut calls = self.0.lock().unwrap();
        let recent = calls.entry(session.to_owned()).or_default();
        recent.retain(|at| now - at < 60_000);
        if recent.len() >= PER_MINUTE {
            return false;
        }
        recent.push(now);
        true
    }
}

/// Everything `open_for_user` keeps for the server's life.
#[derive(Default)]
pub(crate) struct OpenForUser {
    pub(crate) devices: UserDevices,
    pub(crate) globals: GlobalClients,
    pub(crate) broker: Broker,
    pub(crate) limiter: Limiter,
}

/// What the call opens, once resolved.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Target {
    Chat { project_name: String, session_id: String, provider_id: String, title: String },
    File { project_name: String, file_path: String },
}

impl Target {
    fn describe(&self) -> String {
        match self {
            Self::Chat { title, .. } => format!("chat \"{title}\""),
            Self::File { file_path, .. } => file_path.clone(),
        }
    }

    fn base(&self) -> Value {
        match self {
            Self::Chat { session_id, title, .. } => json!({"kind":"chat","chat":session_id,"title":title}),
            Self::File { file_path, .. } => json!({"kind":"file","file":file_path}),
        }
    }

    /// The `user_open` request a browser tab gets (`UserOpenAsk`).
    pub(crate) fn request(&self) -> Value {
        match self {
            Self::Chat { project_name, session_id, provider_id, title } => {
                json!({"type":USER_OPEN_EVENT,"kind":"chat","projectName":project_name,"sessionId":session_id,"providerId":provider_id,"title":title})
            }
            Self::File { project_name, file_path } => json!({"type":USER_OPEN_EVENT,"kind":"file","projectName":project_name,"filePath":file_path}),
        }
    }

    /// The Telegram button's label.
    fn label(&self) -> String {
        match self {
            Self::Chat { title, .. } => format!("Open chat · {title}"),
            Self::File { file_path, .. } => format!("Open {}", file_path.rsplit('/').next().unwrap_or(file_path)),
        }
    }
}

/// What was asked for: exactly one of `chat` and `file`, nothing else.
#[derive(Debug, PartialEq)]
pub(crate) enum Ask {
    Chat(String),
    File(String),
}

pub(crate) fn parse_args(args: &Value) -> Result<Ask, String> {
    let empty = serde_json::Map::new();
    let obj = args.as_object().unwrap_or(&empty);
    if let Some(key) = obj.keys().find(|k| *k != "chat" && *k != "file") {
        return Err(format!("Unknown field `{}`: give `chat` or `file`.", key.chars().take(40).collect::<String>()));
    }
    let text = |k: &str| obj.get(k).and_then(Value::as_str).map(|s| crate::database::js_trim(s).to_owned()).unwrap_or_default();
    let (chat, file) = (text("chat"), text("file"));
    if chat.is_empty() == file.is_empty() {
        return Err("Give exactly one of `chat` (a session id of this project) or `file` (a file inside this project).".into());
    }
    if !chat.is_empty() {
        if chat.encode_utf16().count() > 256 {
            return Err("`chat` is a chat's session id.".into());
        }
        return Ok(Ask::Chat(chat));
    }
    Ok(Ask::File(file))
}

pub(crate) fn answer(body: Value, failed: bool) -> Value {
    crate::mcp_http::text_result(&body.to_string(), failed)
}

pub(crate) fn refuse(message: &str) -> Value {
    answer(json!({"status":"refused","message":message}), true)
}

pub(crate) fn rate_limited() -> Value {
    refuse(&format!("At most {PER_MINUTE} tabs a minute are opened for the user. Wait, or tell them where it is."))
}

pub(crate) fn no_recent_device(target: &Target) -> Value {
    with_base(target, json!({"status":"no-device","message":"The user has not answered or written to you from any device in the last 15 minutes, so nothing was opened. Tell them where it is instead."}), false)
}

pub(crate) fn telegram_answer(target: &Target, sent: bool) -> Value {
    if !sent {
        return with_base(target, json!({"status":"no-device","message":"The user answered from Telegram, and PPM's Telegram bot is not running now, so nothing was sent."}), false);
    }
    with_base(target, json!({"status":"link_sent","message":format!("The user answered from Telegram: a link to the {} was sent there.", target.describe())}), false)
}

pub(crate) fn browser_answer(target: &Target, outcome: Outcome) -> Value {
    match outcome {
        Outcome::Opened => with_base(target, json!({"status":"opened","message":format!("The {} is open on the user's screen.", target.describe())}), false),
        Outcome::Failed(error) => with_base(target, json!({"status":"failed","message":error}), true),
        Outcome::Timeout => with_base(target, json!({"status":"timeout","message":"The user's screen did not answer in time; it may or may not have opened."}), true),
        Outcome::NoDevice => with_base(
            target,
            json!({"status":"no-device","message":"The PPM tab the user answered from is closed or offline, so nothing was opened. Tell them where it is instead."}),
            false,
        ),
    }
}

fn with_base(target: &Target, extra: Value, failed: bool) -> Value {
    let mut body = target.base();
    for (k, v) in extra.as_object().into_iter().flatten() {
        body[k] = v.clone();
    }
    answer(body, failed)
}

/// `/project/<name>/editor/<path>`: the address the app opens a project's file at.
pub(crate) fn file_open_path(project_name: &str, file_path: &str) -> String {
    let enc = crate::notifications::format::encode_component;
    format!("/project/{}/editor/{}", enc(project_name), file_path.split('/').map(enc).collect::<Vec<_>>().join("/"))
}

/// The address a phone opens the target at, from PPM's link base (`notificationLink`).
pub(crate) fn link_of(base: &str, target: &Target) -> String {
    let path = match target {
        Target::Chat { project_name, session_id, provider_id, .. } => {
            crate::notifications::format::notification_path(project_name, session_id, Some(provider_id), None)
        }
        Target::File { project_name, file_path } => file_open_path(project_name, file_path),
    };
    format!("{}{path}", base.trim_end_matches('/'))
}

/// The tool on the live server: the caller is the chat the endpoint resolved from its token.
pub(crate) async fn call(s: &crate::Server, project: &str, session: &str, args: Value) -> Result<Value, crate::api::Failure> {
    let canonical = s.chats.canonical_of(session);
    let lookup = canonical.clone();
    let manager = crate::api::db(s.clone(), move |db| Ok(crate::assistant::report_tools::is_reporting_manager(db, &lookup)?)).await?;
    if !manager {
        return Ok(crate::mcp_http::text_result(NOT_A_MANAGER, true));
    }
    let now = chrono::Utc::now().timestamp_millis();
    if !s.open_for_user.limiter.take(&canonical, now) {
        return Ok(rate_limited());
    }
    let ask = match parse_args(&args) {
        Ok(a) => a,
        Err(e) => return Ok(refuse(&e)),
    };
    let target = match resolve(s, project, &canonical, ask).await? {
        Ok(t) => t,
        Err(e) => return Ok(refuse(&e)),
    };
    let Some(device) = s.open_for_user.devices.current(&canonical, now) else {
        return Ok(no_recent_device(&target));
    };
    match device {
        UserDevice::Telegram { chat_id, .. } => {
            let url = link_of(&crate::notifications::cached_link_base(s), &target);
            let sent = crate::assistant::telegram::bridge::send_link(s, &chat_id, &target.label(), &url).await;
            Ok(telegram_answer(&target, sent))
        }
        UserDevice::Browser { client_id, .. } => {
            let auth_on = crate::api::auth_enabled(s).await;
            let token_ok = |t: Option<&str>| !auth_on || s.token.is(t);
            let outcome = s.open_for_user.broker.open(&client_id, target.request(), TIMEOUT, |frame| s.open_for_user.globals.send_to(&client_id, frame, &token_ok)).await;
            Ok(browser_answer(&target, outcome))
        }
    }
}

/// A chat of the caller's project, or a file inside it; a message for the agent otherwise.
async fn resolve(s: &crate::Server, project: &str, caller: &str, ask: Ask) -> Result<Result<Target, String>, crate::api::Failure> {
    let (server, project, caller) = (s.clone(), project.to_owned(), caller.to_owned());
    crate::api::db(s.clone(), move |db| {
        use rusqlite::OptionalExtension;
        let project_path = crate::api::project_path(db, &project)?;
        match ask {
            Ask::Chat(raw) => {
                let id = crate::assistant::hub_tools::resolve_migrated_in_db(db, &raw);
                let found: Option<String> = db
                    .query_row(
                        "SELECT s.project FROM chat_sessions s LEFT JOIN codex_sessions c ON c.id=s.id WHERE s.id=?1 OR c.thread_id=?1 LIMIT 1",
                        [&id],
                        |r| r.get::<_, Option<String>>(0),
                    )
                    .optional()?
                    .flatten();
                if found.as_deref() != Some(project.as_str()) {
                    let shown: String = raw.chars().take(60).collect();
                    return Ok(Err(format!("{shown} is not a chat of {project}: you can open only this project's chats.")));
                }
                let provider_id = crate::notifications::dispatcher::provider_of(db, &id).unwrap_or_else(|| "claude".into());
                let title = display_title(db, &id).unwrap_or_else(|| "Chat".into());
                Ok(Ok(Target::Chat { project_name: project, session_id: id, provider_id, title }))
            }
            Ask::File(path) => {
                let home = std::env::var_os("HOME").map(std::path::PathBuf::from).unwrap_or_default();
                let rules = crate::assistant::tab_target::Rules::new(&server.home, &home, Some(server.protected.clone()));
                let listed = crate::assistant::project_scope::Listed { name: project.clone(), path: project_path };
                let _ = caller;
                match crate::assistant::tab_target::resolve_target(&rules, &home, Some(&listed), &json!(path), None) {
                    Err(e) => Ok(Err(e)),
                    // Inside the project, the link followed too: `tab_target` names any other file absolutely.
                    Ok(t) if t.folder || t.project_name.as_deref() != Some(project.as_str()) => {
                        Ok(Err(format!("{} is not a file inside {project}: you can open only this project's files.", t.display)))
                    }
                    Ok(t) => Ok(Ok(Target::File { project_name: project, file_path: t.file_path })),
                }
            }
        }
    })
    .await
}

/// A chat's title as the user sees it (`sessionDisplayTitle`): the one they set, else the one it was created with.
pub(crate) fn display_title(db: &rusqlite::Connection, id: &str) -> Option<String> {
    use rusqlite::OptionalExtension;
    let set: Option<String> = db.query_row("SELECT title FROM session_titles WHERE session_id=?1", [id], |r| r.get(0)).optional().ok().flatten();
    if let Some(t) = set.map(|t| crate::database::js_trim(&t).to_owned()).filter(|t| !t.is_empty()) {
        return Some(t);
    }
    let created: Option<String> = db
        .query_row(
            "SELECT s.title FROM chat_sessions s LEFT JOIN codex_sessions c ON c.id=s.id WHERE s.id=?1 OR c.thread_id=?1 LIMIT 1",
            [id],
            |r| r.get(0),
        )
        .optional()
        .ok()
        .flatten();
    created.map(|t| crate::database::js_trim(&t).to_owned()).filter(|t| !t.is_empty())
}

#[cfg(test)]
#[path = "open_for_user_tests.rs"]
mod tests;
