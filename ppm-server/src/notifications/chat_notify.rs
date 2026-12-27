//! Chat, approval, and spec notification producers (`ws/chat.ts`, `chat-approval-notification.ts`,
//! `notification-format.ts`, `manager-spec-live.ts`).
use super::dispatcher::{broadcast, DetailStyle, Options, Outcome, Payload};
use crate::{api, Server};
use regex::Regex;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::{
    collections::VecDeque,
    path::Path,
    sync::{Arc, LazyLock, Mutex},
};

/// Strict FIFO serializer for session unread/read and immediate (`delay == 0`) feed mutations.
///
/// Producers (`on_chat_done`, `on_approval_shown`) reserve a ticket synchronously before the
/// triggering WS frame (`done`, `approval_request`, `stopped`) is sent to clients. `/read`,
/// `/unread`, `DELETE`, and immediate feed writes acquire tickets in reservation order so a
/// browser reacting to `done`/card with `POST /read` can never overtake the producer's
/// `increment_session_unread` or immediate feed write.
#[derive(Clone, Default)]
pub struct UnreadOrder(Arc<UnreadOrderInner>);

#[derive(Default)]
struct UnreadOrderInner {
    state: Mutex<UnreadOrderState>,
    notify: tokio::sync::Notify,
}

#[derive(Default)]
struct UnreadOrderState {
    next_id: u64,
    queue: VecDeque<u64>,
}

/// Reserved slot in [`UnreadOrder`]. Automatically released on drop so early returns, errors,
/// panics, or unshown cards can never stall later `/read` calls.
pub struct UnreadTicket {
    order: Arc<UnreadOrderInner>,
    id: u64,
    active: bool,
}

impl UnreadOrder {
    /// Synchronously reserves the next FIFO slot at event time (before WS publish).
    pub fn reserve(&self) -> UnreadTicket {
        let mut st = self.0.state.lock().unwrap();
        let id = st.next_id;
        st.next_id += 1;
        st.queue.push_back(id);
        UnreadTicket {
            order: self.0.clone(),
            id,
            active: true,
        }
    }

    /// Reserves a slot and waits until every earlier slot has finished.
    pub async fn enter(&self) -> UnreadTicket {
        let ticket = self.reserve();
        ticket.wait_turn().await;
        ticket
    }

    /// Waits for every ticket reserved before this call to finish.
    pub async fn flush(&self) {
        let _ = self.enter().await;
    }
}

impl UnreadTicket {
    /// Waits until this ticket reaches the front of the FIFO queue.
    pub async fn wait_turn(&self) {
        loop {
            let notified = self.order.notify.notified();
            tokio::pin!(notified);
            // Register as a waiter before inspecting the queue so no wakeup can be missed.
            notified.as_mut().enable();
            {
                let st = self.order.state.lock().unwrap();
                if st.queue.front() == Some(&self.id) {
                    return;
                }
            }
            notified.await;
        }
    }
}

impl Drop for UnreadTicket {
    fn drop(&mut self) {
        if !self.active {
            return;
        }
        self.active = false;
        let mut st = self.order.state.lock().unwrap();
        if let Some(pos) = st.queue.iter().position(|&x| x == self.id) {
            st.queue.remove(pos);
        }
        drop(st);
        self.order.notify.notify_waiters();
    }
}

const VAULT_CARD_APPROVAL: &str = "ppm:vault";
const VAULT_NOTIFICATION_BODY: &str = "Unlock needed in the PPM vault";
const DB_EXECUTE_APPROVAL: &str = "ppm:db_execute";
const SESSION_COLLAB_APPROVAL: &str = "ppm:session_collab";
const PASSWORD_WITHHELD: &str =
    "(Not shown here: it sets or uses a password. Open the chat in PPM to read it.)";
const SESSION_MISSING_HEAD: &str = "Claude Code no longer has this chat's history";

static MENTIONS_PASSWORD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)pass(?:word|wd)|identified").unwrap());
static MAX_TURNS_LIMIT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)maximum number of turns \((\d+)\)").unwrap());

pub(crate) fn increment_session_unread(
    db: &Connection,
    session_id: &str,
    kind: &str,
    title: Option<&str>,
    project: Option<&str>,
) -> rusqlite::Result<()> {
    let project = project.filter(|p| !p.is_empty());
    let title = title.filter(|t| !t.is_empty());
    db.execute(
        "INSERT INTO session_unread(session_id,count,type,project,title) VALUES(?1,1,?2,?3,?4)
         ON CONFLICT(session_id) DO UPDATE SET
           count=session_unread.count+1,
           type=excluded.type,
           title=coalesce(excluded.title,session_unread.title),
           project=coalesce(session_unread.project,excluded.project)",
        params![session_id, kind, project, title],
    )
    .map(|_| ())
}

pub(crate) fn unread_count(db: &Connection, session_id: &str) -> i64 {
    db.query_row(
        "SELECT count FROM session_unread WHERE session_id=?1",
        [session_id],
        |r| r.get::<_, i64>(0),
    )
    .optional()
    .ok()
    .flatten()
    .unwrap_or(0)
}

fn unread_count_on_disk(home: &Path, db_id: (u64, u64), session_id: &str) -> bool {
    let Ok(db) = crate::storage::open_known(home, Some(db_id)) else {
        return true;
    };
    unread_count(&db, session_id) > 0
}

fn session_title(db: &Connection, session_id: &str) -> Option<String> {
    let custom: Option<String> = db
        .query_row(
            "SELECT title FROM session_titles WHERE session_id=?1",
            [session_id],
            |r| r.get(0),
        )
        .optional()
        .ok()
        .flatten()
        .filter(|t: &String| !t.is_empty());
    if custom.is_some() {
        return custom;
    }
    let chat: Option<String> = db
        .query_row(
            "SELECT s.title FROM chat_sessions s
             LEFT JOIN codex_sessions cx ON cx.id = s.id
             LEFT JOIN antigravity_sessions ag ON ag.id = s.id
             LEFT JOIN cursor_sessions cur ON cur.id = s.id
             WHERE s.id = ?1 OR cx.thread_id = ?1 OR ag.acp_id = ?1 OR cur.cli_id = ?1",
            [session_id],
            |r| r.get(0),
        )
        .optional()
        .ok()
        .flatten()
        .filter(|t: &String| !t.is_empty());
    if chat.is_some() {
        return chat;
    }
    db.query_row(
        "SELECT title FROM assistant_sessions WHERE id=?1",
        [session_id],
        |r| r.get::<_, String>(0),
    )
    .optional()
    .ok()
    .flatten()
    .filter(|t| !t.is_empty())
}

fn is_spawned(db: &Connection, session_id: &str) -> bool {
    db.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM chat_spawns
            WHERE child = ?1
               OR child = coalesce((SELECT id FROM codex_sessions WHERE thread_id = ?1), ?1)
               OR child = coalesce((SELECT id FROM antigravity_sessions WHERE acp_id = ?1), ?1)
               OR child = coalesce((SELECT id FROM cursor_sessions WHERE cli_id = ?1), ?1)
        )",
        [session_id],
        |r| r.get::<_, bool>(0),
    )
    .unwrap_or(false)
}

fn fallback_session_title(session_id: &str) -> String {
    let prefix: String = session_id.chars().take(8).collect();
    format!("Session {prefix}")
}

/// Port of TS `describeTurnStop` (`src/shared/turn-stop.ts`).
pub fn describe_turn_stop(stop: &Value) -> Option<(String, Option<String>)> {
    let msg = stop.get("message")?.as_str()?;
    let subtype = stop.get("subtype").and_then(Value::as_str);
    if subtype == Some("error_session_missing") {
        let rest: Vec<&str> = msg
            .split('\n')
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .skip(1)
            .collect();
        return Some((
            SESSION_MISSING_HEAD.to_owned(),
            (!rest.is_empty()).then(|| rest.join(" ")),
        ));
    }
    if subtype == Some("error_max_turns") {
        let title = match MAX_TURNS_LIMIT.captures(msg).and_then(|c| c.get(1)) {
            Some(m) => format!("Stopped after {} steps (Max Turns)", m.as_str()),
            None => "Stopped at the Max Turns limit".to_owned(),
        };
        return Some((
            title,
            Some("That is the step limit for one message, set in Settings → AI Provider.".to_owned()),
        ));
    }
    let lines: Vec<&str> = msg
        .split('\n')
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let title = match lines.first() {
        Some(first) => format!("Stopped: {}", first.strip_suffix('.').unwrap_or(first)),
        None => "Stopped by an error".to_owned(),
    };
    let detail = (lines.len() > 1).then(|| lines[1..].join(" "));
    Some((title, detail))
}

fn db_execute_input<'a>(tool: &str, input: &'a Value) -> Option<&'a serde_json::Map<String, Value>> {
    if tool != DB_EXECUTE_APPROVAL {
        return None;
    }
    let map = input.as_object()?;
    if map.get("connectionId").is_some_and(Value::is_number)
        && map.get("connectionName").is_some_and(Value::is_string)
        && map.get("sql").is_some_and(Value::is_string)
    {
        Some(map)
    } else {
        None
    }
}

fn collab_input<'a>(tool: &str, input: &'a Value) -> Option<&'a serde_json::Map<String, Value>> {
    if tool != SESSION_COLLAB_APPROVAL {
        return None;
    }
    let map = input.as_object()?;
    match crate::collab::approval_card_kind(map.get("kind").and_then(Value::as_str)?) {
        "schedule" | "org" => map
            .get("summary")
            .and_then(Value::as_object)
            .and_then(|s| s.get("headline"))
            .and_then(Value::as_str)
            .map(|_| map),
        "spec_manager" => map
            .get("projectName")
            .and_then(Value::as_str)
            .map(|_| map),
        "create" | "pair_limit" | "escalation" | "message" | "browser" => Some(map),
        _ => None,
    }
}

/// Port of TS `collabApprovalTitle` (`src/services/notification-format.ts`).
pub fn collab_approval_title(input: &serde_json::Map<String, Value>) -> String {
    let s = |k: &str| input.get(k).and_then(Value::as_str).unwrap_or("");
    match crate::collab::approval_card_kind(s("kind")) {
        "create" if input.get("manager").and_then(Value::as_bool) == Some(true) => {
            let proj = input
                .get("projectName")
                .and_then(Value::as_str)
                .unwrap_or("a project");
            format!("Assistant wants to create the manager chat for {proj}")
        }
        "create" if input.get("design").is_some_and(Value::is_object) => {
            let title = input
                .get("design")
                .and_then(|d| d.get("title"))
                .and_then(Value::as_str)
                .unwrap_or("");
            format!("AI wants to open a Design chat for {title}")
        }
        "create" => format!("AI wants to open a session: {}", s("title")),
        "pair_limit" => format!(
            "Sessions reached their message limit ({}/{})",
            input.get("sent").map_or_else(|| "0".into(), Value::to_string),
            input.get("limit").map_or_else(|| "0".into(), Value::to_string),
        ),
        "message" => format!(
            "Assistant wants to message a chat in {}: {}",
            s("projectName"),
            s("targetTitle")
        ),
        "schedule" | "org" => {
            let headline = input
                .get("summary")
                .and_then(|v| v.get("headline"))
                .and_then(Value::as_str)
                .unwrap_or("");
            format!("AI asks: {headline}")
        }
        "browser" => "AI wants to use PPM's web browser for this whole chat".to_owned(),
        "spec_manager" => "The manager chat asks to manage specs for you".to_owned(),
        _ => format!(
            "AI wants to message a session with more permissions: {}",
            s("targetTitle")
        ),
    }
}

/// Port of TS `describeApprovalInput` (`src/services/notification-format.ts`).
pub fn describe_approval_input(tool: &str, input: &Value) -> (Option<String>, Option<DetailStyle>) {
    let Some(map) = input.as_object() else {
        return (None, None);
    };
    if let Some(db) = db_execute_input(tool, input) {
        let reason = db.get("reason").and_then(Value::as_str).unwrap_or("");
        if reason.is_empty() {
            return (None, None);
        }
        let detail = if MENTIONS_PASSWORD.is_match(reason) {
            PASSWORD_WITHHELD.to_owned()
        } else {
            reason.to_owned()
        };
        return (Some(detail), Some(DetailStyle::Quote));
    }
    if let Some(collab) = collab_input(tool, input) {
        let s = |k: &str| collab.get(k).and_then(Value::as_str).unwrap_or("");
        let detail = match crate::collab::approval_card_kind(s("kind")) {
            "create" => s("task").to_owned(),
            "escalation" | "message" => s("message").to_owned(),
            "schedule" | "org" => "Open the chat in PPM to read it and answer.".to_owned(),
            "spec_manager" => {
                "Everything you can do in the Spec pane, until you revoke it in Settings".to_owned()
            }
            "browser" => match collab.get("url").and_then(Value::as_str).filter(|u| !u.is_empty()) {
                Some(url) => format!("Drive PPM's web browser, starting at {url}. Allow covers this whole chat for {h} hours.", h = crate::web_browser::ai_control::AI_GRANT_HOURS),
                None => format!("Drive PPM's web browser. Allow covers this whole chat for {h} hours.", h = crate::web_browser::ai_control::AI_GRANT_HOURS),
            },
            _ => format!("To: {}", s("targetTitle")),
        };
        return (Some(detail), Some(DetailStyle::Quote));
    }
    if tool == "AskUserQuestion" {
        if let Some(questions) = map.get("questions").and_then(Value::as_array) {
            let first = questions
                .first()
                .and_then(|q| q.get("question"))
                .and_then(Value::as_str)
                .unwrap_or("");
            if !first.is_empty() {
                let more = if questions.len() > 1 {
                    format!(" (+{} more)", questions.len() - 1)
                } else {
                    String::new()
                };
                return (Some(format!("{first}{more}")), Some(DetailStyle::Quote));
            }
        }
        return (None, None);
    }
    let command = match map.get("command") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(" "),
        _ => String::new(),
    };
    if !command.is_empty() {
        return (Some(command), Some(DetailStyle::Code));
    }
    for key in ["file_path", "notebook_path", "path", "url"] {
        if let Some(v) = map.get(key).and_then(Value::as_str).filter(|s| !s.is_empty()) {
            return (Some(v.to_owned()), Some(DetailStyle::Code));
        }
    }
    (None, None)
}

/// Build `(event_kind, payload)` for an approval card becoming visible in a chat.
pub fn approval_payload(
    project_name: &str,
    session_id: &str,
    provider_id: &str,
    session_title: Option<&str>,
    card: &Value,
) -> (&'static str, Payload) {
    let tool = card["tool"].as_str().unwrap_or("");
    let input = &card["input"];
    let is_question = tool == "AskUserQuestion";
    let collab = collab_input(tool, input);
    let kind = if is_question {
        "question"
    } else if collab.is_some() {
        "collab_approval"
    } else {
        "approval_request"
    };

    if tool == VAULT_CARD_APPROVAL {
        return (
            kind,
            Payload {
                title: "PPM vault".to_owned(),
                body: VAULT_NOTIFICATION_BODY.to_owned(),
                project: project_name.to_owned(),
                session_id: session_id.to_owned(),
                provider_id: (!provider_id.is_empty()).then(|| provider_id.to_owned()),
                ..Default::default()
            },
        );
    }

    let project = if project_name.is_empty() {
        "Project"
    } else {
        project_name
    };
    let s_title = session_title
        .filter(|t| !t.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| fallback_session_title(session_id));
    let (detail, detail_style) = if let Some(headline) = card
        .get("summary")
        .and_then(|s| s.get("headline"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        (Some(headline.to_owned()), Some(DetailStyle::Quote))
    } else {
        describe_approval_input(tool, input)
    };
    let db = db_execute_input(tool, input);
    let title = if is_question {
        "AI has a question".to_owned()
    } else if let Some(c) = collab {
        collab_approval_title(c)
    } else {
        "Waiting for approval".to_owned()
    };
    let body = if is_question || collab.is_some() {
        format!("{project} — {s_title}")
    } else if let Some(db) = db {
        format!(
            "{project} — AI wants to change {}",
            db["connectionName"].as_str().unwrap_or("")
        )
    } else {
        format!("{project} — {tool} needs permission")
    };
    (
        kind,
        Payload {
            title,
            body,
            project: project_name.to_owned(),
            session_id: session_id.to_owned(),
            provider_id: (!provider_id.is_empty()).then(|| provider_id.to_owned()),
            session_title: Some(s_title),
            detail,
            detail_style,
            ..Default::default()
        },
    )
}

/// Build the `done` notification payload (`ws/chat.ts:2216`).
pub fn done_payload(
    project_name: &str,
    session_id: &str,
    provider_id: &str,
    session_title: Option<&str>,
    final_text: Option<&str>,
    turn_stop: Option<&Value>,
) -> Payload {
    let project = if project_name.is_empty() {
        "Project"
    } else {
        project_name
    };
    let s_title = session_title
        .filter(|t| !t.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| fallback_session_title(session_id));
    let stopped = turn_stop.and_then(describe_turn_stop);
    let detail = match &stopped {
        Some((title, detail)) => Some(match detail {
            Some(d) => format!("{title}\n{d}"),
            None => title.clone(),
        }),
        None => final_text.filter(|t| !t.is_empty()).map(str::to_owned),
    };
    Payload {
        title: if stopped.is_some() {
            "Chat stopped".to_owned()
        } else {
            "Chat completed".to_owned()
        },
        body: format!("{project} — {s_title}"),
        project: project_name.to_owned(),
        session_id: session_id.to_owned(),
        provider_id: (!provider_id.is_empty()).then(|| provider_id.to_owned()),
        session_title: Some(s_title),
        detail,
        detail_style: Some(DetailStyle::Quote),
        ..Default::default()
    }
}

/// Why the user is notified about a waiting spec document (`SpecWaitingReason` in TS).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpecWaitingReason {
    Submitted,
    LeftToUser,
    HoldEnded,
}

impl SpecWaitingReason {
    pub fn detail(self) -> &'static str {
        match self {
            Self::Submitted => "Approve it or ask for changes in the Spec pane.",
            Self::LeftToUser => "Your manager chat left this one to you.",
            Self::HoldEnded => "Your manager chat did not review it in time.",
        }
    }
}

/// Port of TS `specWaitingPayload` (`src/services/notification-format.ts`).
#[cfg(test)]
pub fn spec_waiting_payload(
    project_name: &str,
    title: &str,
    file: &str,
    session_id: Option<&str>,
) -> Payload {
    spec_waiting_payload_for(project_name, title, file, session_id, SpecWaitingReason::Submitted)
}

/// `spec_waiting_payload` with explicit `SpecWaitingReason`.
pub fn spec_waiting_payload_for(
    project_name: &str,
    title: &str,
    file: &str,
    session_id: Option<&str>,
    reason: SpecWaitingReason,
) -> Payload {
    let body = [project_name, title, file]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" — ");
    Payload {
        title: "Spec waiting for your approval".to_owned(),
        body,
        project: project_name.to_owned(),
        session_id: session_id.unwrap_or("").to_owned(),
        detail: Some(reason.detail().to_owned()),
        detail_style: Some(DetailStyle::Quote),
        ..Default::default()
    }
}

/// Called whenever an approval or question card becomes the session's visible `pendingApproval`,
/// using a ticket reserved before the card frame was broadcast on the chat socket.
pub fn on_approval_shown_with_ticket(
    s: Server,
    project: String,
    session_id: String,
    provider_id: String,
    card: Value,
    state: Arc<Mutex<Value>>,
    ticket: UnreadTicket,
) {
    // Unattended extension approvals are pre-denied before becoming interactive cards.
    if card.get("approved").and_then(Value::as_bool) == Some(false) {
        return;
    }
    let Ok(rt) = tokio::runtime::Handle::try_current() else {
        return;
    };
    rt.spawn(async move {
        let _ = run_approval_shown(s, project, session_id, provider_id, card, state, ticket).await;
    });
}

#[cfg(test)]
#[derive(Default)]
struct ProducerTestBarriers {
    before_increment: Option<(tokio::sync::oneshot::Sender<()>, tokio::sync::oneshot::Receiver<()>)>,
    after_still_unseen: Option<(tokio::sync::oneshot::Sender<()>, tokio::sync::oneshot::Receiver<()>)>,
}

async fn run_approval_shown(
    s: Server,
    project: String,
    session_id: String,
    provider_id: String,
    card: Value,
    state: Arc<Mutex<Value>>,
    ticket: UnreadTicket,
) -> Outcome {
    run_approval_shown_inner(
        s,
        project,
        session_id,
        provider_id,
        card,
        state,
        ticket,
        #[cfg(test)]
        ProducerTestBarriers::default(),
    )
    .await
}

async fn run_approval_shown_inner(
    s: Server,
    project: String,
    session_id: String,
    provider_id: String,
    card: Value,
    state: Arc<Mutex<Value>>,
    ticket: UnreadTicket,
    #[cfg(test)] mut barriers: ProducerTestBarriers,
) -> Outcome {
    ticket.wait_turn().await;
    #[cfg(test)]
    if let Some((entered, release)) = barriers.before_increment.take() {
        let _ = entered.send(());
        let _ = release.await;
    }
    let request_id = card["requestId"].as_str().unwrap_or("").to_owned();
    let tool = card["tool"].as_str().unwrap_or("");
    let n_type = if tool == "AskUserQuestion" {
        "question"
    } else if collab_input(tool, &card["input"]).is_some() {
        "collab_approval"
    } else {
        "approval_request"
    };
    let sid_db = session_id.clone();
    let proj_db = project.clone();
    let title = match api::db(s.clone(), move |db| {
        let title = session_title(db, &sid_db);
        increment_session_unread(
            db,
            &sid_db,
            n_type,
            title.as_deref(),
            Some(&proj_db),
        )?;
        Ok(title)
    })
    .await
    {
        Ok(title) => title,
        Err(err) => {
            log_warn!("notify", "failed to increment unread for session {session_id} ({n_type}): {}",
                err.1
            );
            return Outcome::Off;
        }
    };
    let _ = s.events.send(
        json!({
            "type": "session:unread_changed",
            "sessionId": session_id,
            "unreadCount": -1,
            "unreadType": n_type,
            "projectName": project,
            "sessionTitle": title,
        })
        .to_string(),
    );
    if crate::assistant::telegram::bridge::suppresses_notification(&session_id, "approval") {
        return Outcome::Off;
    }
    let (kind, payload) = approval_payload(
        &project,
        &session_id,
        &provider_id,
        title.as_deref(),
        &card,
    );
    let home = s.home.clone();
    let db_id = s.db_id;
    let sid_check = session_id.clone();
    let still_unseen: Box<dyn Fn() -> bool + Send + Sync> = Box::new(move || {
        let still_shown = !request_id.is_empty()
            && state
                .lock()
                .ok()
                .is_some_and(|st| st["pendingApproval"]["requestId"] == request_id.as_str());
        still_shown && unread_count_on_disk(&home, db_id, &sid_check)
    });
    broadcast(
        &s,
        kind,
        payload,
        Options {
            still_unseen: Some(still_unseen),
            unread_ticket: Some(ticket),
            #[cfg(test)]
            after_still_unseen_barrier: barriers.after_still_unseen.take(),
            ..Default::default()
        },
    )
    .await
}

/// Whether the chat's own "Chat completed" is held back now. It reads the wake queue and the chats, so a caller holding a
/// chat's `state` samples it before taking that lock (`chat::socket`'s lock order) and passes it to `on_chat_done_sampled`.
pub(crate) fn done_suppressed(s: &Server, session_id: &str) -> bool {
    crate::assistant::telegram::bridge::suppresses_notification(session_id, "done")
        || crate::assistant::startup::suppresses_done_notification(session_id)
        || s.spec_holds.suppresses(s, session_id)
}

/// Whether a chat owes the user a "Chat completed" (ppm/108): only once the chat is done and waits for them. One per
/// chat, kept by its actor. The user writing sets `owed`; anything that makes the chat run again bumps `runs`, which
/// voids a notification still waiting out its delay; sending one, or the user having read the chat, clears `owed`. So
/// a chain of turns (follow-ups after background work, reports from other chats) sends at most one, at its end, and a
/// turn nobody but another chat, PPM or a schedule opened sends none.
#[derive(Clone, Default)]
pub struct DoneGate(Arc<Mutex<DoneGateState>>);

#[derive(Default)]
struct DoneGateState {
    owed: bool,
    runs: u64,
}

/// The chat the moment a turn ends.
#[derive(Clone, Copy, Debug, Default)]
pub struct TurnEnd {
    /// A message waits in the queue: its turn starts at once.
    pub queued: bool,
    /// Background work (a shell, a subagent, a monitor) still runs in the CLI, which carries on when it ends.
    pub background: bool,
    /// A card waits for the user; it has a notification of its own.
    pub card: bool,
    /// The turn stopped on an error ("Chat stopped"): the chat cannot go on by itself, whoever opened the turn.
    pub stopped: bool,
}

/// Why a turn's end sends no "Chat completed".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DoneSkip {
    /// No message of the user's since the last one was sent or read.
    NotAsked,
    Queued,
    Background,
    Card,
}

/// A turn's end that may notify, if nothing changes before the delay is over.
#[derive(Clone)]
pub struct DoneDue {
    gate: DoneGate,
    runs: u64,
    stopped: bool,
}

impl DoneGate {
    /// A message of the user's reached the provider.
    pub fn user_wrote(&self) {
        self.0.lock().unwrap().owed = true;
    }
    /// The chat started running again.
    pub fn ran(&self) {
        self.0.lock().unwrap().runs += 1;
    }
    pub fn at_turn_end(&self, end: TurnEnd) -> Result<DoneDue, DoneSkip> {
        let st = self.0.lock().unwrap();
        if !st.owed && !end.stopped {
            return Err(DoneSkip::NotAsked);
        }
        if end.queued {
            return Err(DoneSkip::Queued);
        }
        if end.background {
            return Err(DoneSkip::Background);
        }
        if end.card {
            return Err(DoneSkip::Card);
        }
        Ok(DoneDue { gate: self.clone(), runs: st.runs, stopped: end.stopped })
    }
}

impl DoneDue {
    /// Still true after the delay: the chat has not run since, and the user is still owed it (or it stopped on an error).
    pub fn still_due(&self) -> bool {
        let st = self.gate.0.lock().unwrap();
        st.runs == self.runs && (st.owed || self.stopped)
    }
    /// The user was told, or saw the chat: the next one waits for their next message.
    pub fn settle(&self) {
        self.gate.0.lock().unwrap().owed = false;
    }
    #[cfg(test)]
    pub(crate) fn now() -> Self {
        let gate = DoneGate::default();
        gate.user_wrote();
        gate.at_turn_end(TurnEnd::default()).unwrap()
    }
}

/// Called when a chat turn finishes (`done` or cancel), synchronously reserving an unread-order
/// ticket before the terminal event reaches clients, then marking it unread and broadcasting `done`.
#[allow(clippy::too_many_arguments)]
pub fn on_chat_done(
    s: Server,
    project: String,
    session_id: String,
    provider_id: String,
    final_text: Option<String>,
    turn_stop: Option<Value>,
    is_extension: bool,
    notify_on_done: bool,
    due: Result<DoneDue, DoneSkip>,
) {
    // Evaluate suppressors synchronously before `Lifecycle::TurnEnded` clears active wake/mirror state
    // (matching TS `ws/chat.ts:2212`).
    let suppressed = done_suppressed(&s, &session_id);
    on_chat_done_sampled(s, project, session_id, provider_id, final_text, turn_stop, is_extension, notify_on_done, suppressed, due);
}

/// `on_chat_done` with the suppressors already sampled (`done_suppressed`), for a caller that holds a chat's `state`.
#[allow(clippy::too_many_arguments)]
pub fn on_chat_done_sampled(
    s: Server,
    project: String,
    session_id: String,
    provider_id: String,
    final_text: Option<String>,
    turn_stop: Option<Value>,
    is_extension: bool,
    notify_on_done: bool,
    suppressed: bool,
    due: Result<DoneDue, DoneSkip>,
) {
    let ticket = s.unread_order.reserve();
    let Ok(rt) = tokio::runtime::Handle::try_current() else {
        return;
    };
    rt.spawn(async move {
        let _ = run_chat_done(
            s,
            project,
            session_id,
            provider_id,
            final_text,
            turn_stop,
            is_extension,
            notify_on_done,
            suppressed,
            due,
            ticket,
        )
        .await;
    });
}

#[allow(clippy::too_many_arguments)]
async fn run_chat_done(
    s: Server,
    project: String,
    session_id: String,
    provider_id: String,
    final_text: Option<String>,
    turn_stop: Option<Value>,
    is_extension: bool,
    notify_on_done: bool,
    suppressed: bool,
    due: Result<DoneDue, DoneSkip>,
    ticket: UnreadTicket,
) -> Outcome {
    run_chat_done_inner(
        s,
        project,
        session_id,
        provider_id,
        final_text,
        turn_stop,
        is_extension,
        notify_on_done,
        suppressed,
        due,
        ticket,
        #[cfg(test)]
        ProducerTestBarriers::default(),
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn run_chat_done_inner(
    s: Server,
    project: String,
    session_id: String,
    provider_id: String,
    final_text: Option<String>,
    turn_stop: Option<Value>,
    is_extension: bool,
    notify_on_done: bool,
    suppressed: bool,
    due: Result<DoneDue, DoneSkip>,
    ticket: UnreadTicket,
    #[cfg(test)] mut barriers: ProducerTestBarriers,
) -> Outcome {
    ticket.wait_turn().await;
    #[cfg(test)]
    if let Some((entered, release)) = barriers.before_increment.take() {
        let _ = entered.send(());
        let _ = release.await;
    }
    let sid_db = session_id.clone();
    let proj_db = project.clone();
    let (title, spawned) = match api::db(s.clone(), move |db| {
        let title = session_title(db, &sid_db);
        increment_session_unread(
            db,
            &sid_db,
            "done",
            title.as_deref(),
            Some(&proj_db),
        )?;
        let spawned = is_spawned(db, &sid_db);
        Ok((title, spawned))
    })
    .await
    {
        Ok(v) => v,
        Err(err) => {
            log_warn!("notify", "failed to increment unread for session {session_id} (done): {}",
                err.1
            );
            return Outcome::Off;
        }
    };
    let _ = s.events.send(
        json!({
            "type": "session:unread_changed",
            "sessionId": session_id,
            "unreadCount": -1,
            "unreadType": "done",
            "projectName": project,
            "sessionTitle": title,
        })
        .to_string(),
    );
    let has_stop = turn_stop.as_ref().and_then(describe_turn_stop).is_some();
    if !has_stop && spawned {
        return Outcome::Off;
    }
    if is_extension && !notify_on_done {
        return Outcome::Off;
    }
    if suppressed || done_suppressed(&s, &session_id) {
        return Outcome::Off;
    }
    let due = match due {
        Ok(due) => due,
        Err(why) => {
            log_debug!("notify", "session={session_id} turn done: no notification ({why:?})");
            return Outcome::Off;
        }
    };
    let payload = done_payload(
        &project,
        &session_id,
        &provider_id,
        title.as_deref(),
        final_text.as_deref(),
        turn_stop.as_ref(),
    );
    let home = s.home.clone();
    let db_id = s.db_id;
    let sid_check = session_id.clone();
    let (check, sent) = (due.clone(), due);
    let still_unseen = move || {
        if !check.still_due() {
            log_debug!("notify", "session={sid_check} turn done: no notification (ran again)");
            return false;
        }
        let unseen = unread_count_on_disk(&home, db_id, &sid_check);
        if !unseen {
            check.settle();
        }
        unseen
    };
    broadcast(
        &s,
        "done",
        payload,
        Options {
            still_unseen: Some(Box::new(still_unseen)),
            on_send: Some(Box::new(move || sent.settle())),
            unread_ticket: Some(ticket),
            #[cfg(test)]
            after_still_unseen_barrier: barriers.after_still_unseen.take(),
            ..Default::default()
        },
    )
    .await
}

/// Called when a spec phase waits for user approval (`spec_review`).
pub fn on_spec_waiting(
    s: Server,
    project: String,
    slug: String,
    title: String,
    file: String,
    session_id: Option<String>,
    reason: SpecWaitingReason,
) {
    let Ok(rt) = tokio::runtime::Handle::try_current() else {
        return;
    };
    rt.spawn(async move {
        let sid_opt = session_id.filter(|v| !v.is_empty());
        let payload = spec_waiting_payload_for(&project, &title, &file, sid_opt.as_deref(), reason);
        let own_key = format!("spec-{slug}-{}", sid_opt.as_deref().unwrap_or(&project));
        let db_id = s.db_id;
        // Fresh news only for initial submission; a document left to the user or whose hold ended
        // always notifies even if the user already saw the spec chat.
        let still_unseen: Option<Box<dyn Fn() -> bool + Send + Sync>> =
            if reason == SpecWaitingReason::Submitted {
                sid_opt.map(|sid| {
                    let home = s.home.clone();
                    Box::new(move || unread_count_on_disk(&home, db_id, &sid))
                        as Box<dyn Fn() -> bool + Send + Sync>
                })
            } else {
                None
            };
        let _ = broadcast(
            &s,
            "spec_review",
            payload,
            Options {
                own_key: Some(own_key),
                still_unseen,
                ..Default::default()
            },
        )
        .await;
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn turn_stop_descriptions_match_reference() {
        let missing = json!({
            "subtype": "error_session_missing",
            "message": "Claude Code no longer has this chat's history.\nYour next message starts a new session.\nRecovery is off."
        });
        assert_eq!(
            describe_turn_stop(&missing),
            Some((
                SESSION_MISSING_HEAD.into(),
                Some("Your next message starts a new session. Recovery is off.".into())
            ))
        );
        let max_turns = json!({
            "subtype": "error_max_turns",
            "message": "Reached maximum number of turns (25)"
        });
        assert_eq!(
            describe_turn_stop(&max_turns),
            Some((
                "Stopped after 25 steps (Max Turns)".into(),
                Some("That is the step limit for one message, set in Settings → AI Provider.".into())
            ))
        );
        let generic = json!({"message": "Rate limit hit.\nTry again shortly"});
        assert_eq!(
            describe_turn_stop(&generic),
            Some(("Stopped: Rate limit hit".into(), Some("Try again shortly".into())))
        );
    }

    #[test]
    fn approval_payloads_match_reference_and_withhold_secrets() {
        // Vault card never leaks item, tier, purpose, or detail.
        let vault_card = json!({
            "requestId": "v1",
            "tool": "ppm:vault",
            "input": {"kind": "read-sealed", "purpose": "secret purpose", "item": {"id": "i1", "name": "Passport"}}
        });
        let (kind, payload) = approval_payload("proj", "s1", "claude", Some("My chat"), &vault_card);
        assert_eq!(kind, "approval_request");
        assert_eq!(payload.title, "PPM vault");
        assert_eq!(payload.body, VAULT_NOTIFICATION_BODY);
        assert!(payload.detail.is_none());
        assert!(payload.session_title.is_none());

        // Database execute with password mention is redacted.
        let db_card = json!({
            "requestId": "d1",
            "tool": "ppm:db_execute",
            "input": {"connectionId": 1, "connectionName": "Prod", "sql": "ALTER USER ...", "reason": "Rotate password for app"}
        });
        let (kind, payload) = approval_payload("proj", "s1", "claude", Some("DB chat"), &db_card);
        assert_eq!(kind, "approval_request");
        assert_eq!(payload.title, "Waiting for approval");
        assert_eq!(payload.body, "proj — AI wants to change Prod");
        assert_eq!(payload.detail.as_deref(), Some(PASSWORD_WITHHELD));
        assert_eq!(payload.detail_style, Some(DetailStyle::Quote));

        // AskUserQuestion formats first question and count.
        let q_card = json!({
            "requestId": "q1",
            "tool": "AskUserQuestion",
            "input": {"questions": [{"question": "Which port?"}, {"question": "TLS?"}]}
        });
        let (kind, payload) = approval_payload("proj", "s1", "claude", Some("Setup"), &q_card);
        assert_eq!(kind, "question");
        assert_eq!(payload.title, "AI has a question");
        assert_eq!(payload.body, "proj — Setup");
        assert_eq!(payload.detail.as_deref(), Some("Which port? (+1 more)"));
        assert_eq!(payload.detail_style, Some(DetailStyle::Quote));

        // Session collab create card.
        let collab_card = json!({
            "requestId": "c1",
            "tool": "ppm:session_collab",
            "input": {"kind": "create", "title": "Worker", "task": "Run tests"}
        });
        let (kind, payload) = approval_payload("proj", "s1", "claude", Some("Lead"), &collab_card);
        assert_eq!(kind, "collab_approval");
        assert_eq!(payload.title, "AI wants to open a session: Worker");
        assert_eq!(payload.body, "proj — Lead");
        assert_eq!(payload.detail.as_deref(), Some("Run tests"));

        // A create on Codex reads the same, also in the older shape with the work kind in `kind`.
        for input in [
            json!({"kind": "create", "workKind": "code", "title": "Worker", "providerId": "codex", "task": "Run tests"}),
            json!({"kind": "code", "title": "Worker", "providerId": "codex", "task": "Run tests"}),
        ] {
            let card = json!({"requestId": "c2", "tool": "ppm:session_collab", "input": input});
            let (kind, payload) = approval_payload("proj", "s1", "claude", Some("Lead"), &card);
            assert_eq!(kind, "collab_approval");
            assert_eq!(payload.title, "AI wants to open a session: Worker");
            assert_eq!(payload.detail.as_deref(), Some("Run tests"));
        }

        // Provider Bash command uses code style.
        let bash_card = json!({
            "requestId": "b1",
            "tool": "Bash",
            "input": {"command": "git status"}
        });
        let (kind, payload) = approval_payload("proj", "s1", "claude", Some("Lead"), &bash_card);
        assert_eq!(kind, "approval_request");
        assert_eq!(payload.body, "proj — Bash needs permission");
        assert_eq!(payload.detail.as_deref(), Some("git status"));
        assert_eq!(payload.detail_style, Some(DetailStyle::Code));
    }

    #[test]
    fn unread_increments_and_preserves_first_project() {
        let db = Connection::open_in_memory().unwrap();
        db.execute(
            "CREATE TABLE session_unread(session_id TEXT PRIMARY KEY, count INTEGER NOT NULL, type TEXT, project TEXT, title TEXT)",
            [],
        )
        .unwrap();
        assert_eq!(unread_count(&db, "s1"), 0);
        increment_session_unread(&db, "s1", "done", Some("First"), Some("proj")).unwrap();
        assert_eq!(unread_count(&db, "s1"), 1);
        increment_session_unread(&db, "s1", "question", Some("Updated"), Some("other")).unwrap();
        assert_eq!(unread_count(&db, "s1"), 2);
        let (kind, proj, title): (String, Option<String>, Option<String>) = db
            .query_row(
                "SELECT type, project, title FROM session_unread WHERE session_id='s1'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!((kind.as_str(), proj.as_deref(), title.as_deref()), ("question", Some("proj"), Some("Updated")));
    }

    #[test]
    fn done_and_spec_waiting_payloads_match_reference() {
        let done = done_payload("proj", "s1", "claude", Some("Fix"), Some("All green"), None);
        assert_eq!(done.title, "Chat completed");
        assert_eq!(done.body, "proj — Fix");
        assert_eq!(done.detail.as_deref(), Some("All green"));
        assert_eq!(done.detail_style, Some(DetailStyle::Quote));

        let stopped = done_payload(
            "proj",
            "s1",
            "claude",
            None,
            Some("ignored"),
            Some(&json!({"message": "Boom."})),
        );
        assert_eq!(stopped.title, "Chat stopped");
        assert_eq!(stopped.body, "proj — Session s1");
        assert_eq!(stopped.detail.as_deref(), Some("Stopped: Boom"));

        let spec = spec_waiting_payload("proj", "My Spec", "requirements.md", Some("s1"));
        assert_eq!(spec.title, "Spec waiting for your approval");
        assert_eq!(spec.body, "proj — My Spec — requirements.md");
        assert_eq!(spec.detail.as_deref(), Some("Approve it or ask for changes in the Spec pane."));
    }

    fn setup_ordered_server(delay_seconds: u64, session_id: &str) -> (tempfile::TempDir, Server) {
        let dir = tempfile::tempdir().unwrap();
        let proj_dir = dir.path().join("proj");
        std::fs::create_dir_all(&proj_dir).unwrap();
        let server = crate::test_server(dir.path().to_path_buf());
        let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
        db.execute(
            "INSERT INTO projects(name,path,sort_order) VALUES('proj',?1,0)",
            [proj_dir.to_string_lossy().as_ref()],
        )
        .unwrap();
        db.execute(
            "INSERT INTO chat_sessions(id,project,title,created) VALUES(?1,'proj','Ordered chat','2026-12-02T00:00:00.000Z')",
            [session_id],
        )
        .unwrap();
        let notif = json!({
            "delay_seconds": delay_seconds,
            "events": {
                "done": true,
                "approval_request": true,
                "question": true,
                "collab_approval": true,
            }
        });
        crate::notifications::write(&db, "notifications", &notif).unwrap();
        (dir, server)
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn delayed_done_producer_with_barrier_serializes_before_read_and_leaves_zero_unread_and_read_feed() {
        let (_dir, server) = setup_ordered_server(0, "sess-done-0");
        let ticket = server.unread_order.reserve();
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();

        let prod_server = server.clone();
        let prod = tokio::spawn(async move {
            run_chat_done_inner(
                prod_server,
                "proj".into(),
                "sess-done-0".into(),
                "claude".into(),
                Some("All done".into()),
                None,
                false,
                false,
                false,
                Ok(DoneDue::now()),
                ticket,
                ProducerTestBarriers {
                    before_increment: Some((entered_tx, release_rx)),
                    ..Default::default()
                },
            )
            .await
        });

        // Wait until the producer holds its slot right before increment_session_unread.
        entered_rx.await.unwrap();

        let read_server = server.clone();
        let mut read_task = tokio::spawn(async move {
            crate::basic::sessions::mark_session_read_ordered(
                read_server,
                "proj".into(),
                "sess-done-0".into(),
            )
            .await
        });

        // `/read` must wait for the earlier producer ticket instead of overtaking it.
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(80), &mut read_task)
                .await
                .is_err(),
            "/read overtook a delayed producer still waiting at the barrier"
        );

        release_tx.send(()).unwrap();
        let read_res = read_task.await.unwrap();
        assert!(read_res.is_ok(), "POST /read failed: {read_res:?}");
        assert_eq!(prod.await.unwrap(), Outcome::Sent);

        let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
        assert_eq!(unread_count(&db, "sess-done-0"), 0);
        assert!(!unread_count_on_disk(&server.home, server.db_id, "sess-done-0"));
        let feed = crate::notifications::feed::list(&db, Some(20.0), None).unwrap();
        let rows = feed["rows"].as_array().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["sessionId"], json!("sess-done-0"));
        assert_eq!(rows[0]["read"], json!(true));
        assert_eq!(rows.iter().filter(|r| r["read"] != json!(true)).count(), 0);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn delayed_done_producer_with_delay_suppresses_late_notification_after_read() {
        let (_dir, server) = setup_ordered_server(1, "sess-done-1");
        let ticket = server.unread_order.reserve();
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();

        let prod_server = server.clone();
        let prod = tokio::spawn(async move {
            run_chat_done_inner(
                prod_server,
                "proj".into(),
                "sess-done-1".into(),
                "claude".into(),
                Some("Delayed done".into()),
                None,
                false,
                false,
                false,
                Ok(DoneDue::now()),
                ticket,
                ProducerTestBarriers {
                    before_increment: Some((entered_tx, release_rx)),
                    ..Default::default()
                },
            )
            .await
        });

        entered_rx.await.unwrap();

        let read_server = server.clone();
        let mut read_task = tokio::spawn(async move {
            crate::basic::sessions::mark_session_read_ordered(
                read_server,
                "proj".into(),
                "sess-done-1".into(),
            )
            .await
        });

        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(80), &mut read_task)
                .await
                .is_err(),
            "/read overtook the delayed producer before increment"
        );

        release_tx.send(()).unwrap();
        // Ticket must drop before the 1s delay sleep so `/read` completes right away.
        let read_res = tokio::time::timeout(std::time::Duration::from_millis(500), read_task)
            .await
            .expect("/read was blocked during notification delay sleep")
            .unwrap();
        assert!(read_res.is_ok(), "POST /read failed: {read_res:?}");

        // After the 1s delay, `still_unseen` observes unread == 0 and drops the alert.
        assert_eq!(prod.await.unwrap(), Outcome::Seen);

        let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
        assert_eq!(unread_count(&db, "sess-done-1"), 0);
        let feed = crate::notifications::feed::list(&db, Some(20.0), None).unwrap();
        assert!(feed["rows"].as_array().unwrap().is_empty());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn delayed_approval_producer_with_barrier_serializes_before_read_for_immediate_and_delayed() {
        for (delay, sid, expected_outcome, expected_rows) in [
            (0u64, "sess-app-0", Outcome::Sent, 1usize),
            (1u64, "sess-app-1", Outcome::Seen, 0usize),
        ] {
            let (_dir, server) = setup_ordered_server(delay, sid);
            let card = json!({
                "type": "approval_request",
                "requestId": "req-1",
                "tool": "Bash",
                "input": {"command": "echo hi"},
            });
            let state = Arc::new(Mutex::new(json!({
                "sessionId": sid,
                "pendingApproval": card,
            })));
            let ticket = server.unread_order.reserve();
            let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
            let (release_tx, release_rx) = tokio::sync::oneshot::channel();

            let prod_server = server.clone();
            let sid_owned = sid.to_owned();
            let prod = tokio::spawn(async move {
                run_approval_shown_inner(
                    prod_server,
                    "proj".into(),
                    sid_owned,
                    "claude".into(),
                    card,
                    state,
                    ticket,
                    ProducerTestBarriers {
                        before_increment: Some((entered_tx, release_rx)),
                        ..Default::default()
                    },
                )
                .await
            });

            entered_rx.await.unwrap();

            let read_server = server.clone();
            let sid_read = sid.to_owned();
            let mut read_task = tokio::spawn(async move {
                crate::basic::sessions::mark_session_read_ordered(
                    read_server,
                    "proj".into(),
                    sid_read,
                )
                .await
            });

            assert!(
                tokio::time::timeout(std::time::Duration::from_millis(80), &mut read_task)
                    .await
                    .is_err(),
                "/read overtook delayed approval producer (delay={delay})"
            );

            release_tx.send(()).unwrap();
            let read_res = tokio::time::timeout(std::time::Duration::from_millis(500), read_task)
                .await
                .expect("/read blocked too long")
                .unwrap();
            assert!(read_res.is_ok(), "POST /read failed: {read_res:?}");
            assert_eq!(prod.await.unwrap(), expected_outcome);

            let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
            assert_eq!(unread_count(&db, sid), 0);
            let feed = crate::notifications::feed::list(&db, Some(20.0), None).unwrap();
            let rows = feed["rows"].as_array().unwrap();
            assert_eq!(rows.len(), expected_rows);
            assert_eq!(rows.iter().filter(|r| r["read"] != json!(true)).count(), 0);
            if expected_rows == 1 {
                assert_eq!(rows[0]["read"], json!(true));
            }
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn increment_error_skips_unread_event_and_notification_and_unblocks_read() {
        let (_dir, server) = setup_ordered_server(0, "sess-err");
        {
            let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
            db.execute_batch(
                "CREATE TRIGGER fail_unread BEFORE INSERT ON session_unread
                 BEGIN SELECT RAISE(ABORT, 'forced unread write failure'); END;",
            )
            .unwrap();
        }
        let mut rx = server.events.subscribe();

        let done_ticket = server.unread_order.reserve();
        let done_out = run_chat_done_inner(
            server.clone(),
            "proj".into(),
            "sess-err".into(),
            "claude".into(),
            Some("hello".into()),
            None,
            false,
            false,
            false,
            Ok(DoneDue::now()),
            done_ticket,
            ProducerTestBarriers::default(),
        )
        .await;
        assert_eq!(done_out, Outcome::Off);

        let card = json!({
            "type": "approval_request",
            "requestId": "req-err",
            "tool": "Bash",
            "input": {"command": "ls"},
        });
        let state = Arc::new(Mutex::new(json!({
            "sessionId": "sess-err",
            "pendingApproval": card,
        })));
        let app_ticket = server.unread_order.reserve();
        let app_out = run_approval_shown_inner(
            server.clone(),
            "proj".into(),
            "sess-err".into(),
            "claude".into(),
            card,
            state,
            app_ticket,
            ProducerTestBarriers::default(),
        )
        .await;
        assert_eq!(app_out, Outcome::Off);

        // Neither failed increment emitted a misleading session:unread_changed or feed event.
        assert!(rx.try_recv().is_err(), "failed increment must not broadcast WS events");

        // Subsequent `/read` is not wedged by either failed producer.
        let read_res = tokio::time::timeout(
            std::time::Duration::from_millis(500),
            crate::basic::sessions::mark_session_read_ordered(
                server.clone(),
                "proj".into(),
                "sess-err".into(),
            ),
        )
        .await
        .expect("/read hung after failed producer increment");
        assert!(read_res.is_ok(), "POST /read failed: {read_res:?}");

        let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
        assert_eq!(unread_count(&db, "sess-err"), 0);
        let feed = crate::notifications::feed::list(&db, Some(20.0), None).unwrap();
        assert!(feed["rows"].as_array().unwrap().is_empty());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn read_between_delayed_still_unseen_and_feed_record_leaves_zero_unread_and_no_unread_feed() {
        // Test both `done` and `approval_request` with delay_seconds = 1, pausing right after
        // `still_unseen` succeeds and before `deliver` loads config/provider and writes the feed.
        for is_approval in [false, true] {
            let sid = if is_approval { "sess-mid-app" } else { "sess-mid-done" };
            let (_dir, server) = setup_ordered_server(1, sid);
            let ticket = server.unread_order.reserve();
            let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
            let (release_tx, release_rx) = tokio::sync::oneshot::channel();
            let barriers = ProducerTestBarriers {
                after_still_unseen: Some((entered_tx, release_rx)),
                ..Default::default()
            };

            let prod_server = server.clone();
            let sid_prod = sid.to_owned();
            let prod = tokio::spawn(async move {
                if is_approval {
                    let card = json!({
                        "type": "approval_request",
                        "requestId": "req-mid",
                        "tool": "Bash",
                        "input": {"command": "echo mid"},
                    });
                    let state = Arc::new(Mutex::new(json!({
                        "sessionId": sid_prod,
                        "pendingApproval": card,
                    })));
                    run_approval_shown_inner(
                        prod_server,
                        "proj".into(),
                        sid_prod,
                        "claude".into(),
                        card,
                        state,
                        ticket,
                        barriers,
                    )
                    .await
                } else {
                    run_chat_done_inner(
                        prod_server,
                        "proj".into(),
                        sid_prod,
                        "claude".into(),
                        Some("Delayed body".into()),
                        None,
                        false,
                        false,
                        false,
                        Ok(DoneDue::now()),
                        ticket,
                        barriers,
                    )
                    .await
                }
            });

            // Wait for the 1s delay to expire, `still_unseen` to pass, and the barrier to engage.
            tokio::time::timeout(std::time::Duration::from_secs(3), entered_rx)
                .await
                .expect("timed out waiting for delayed still_unseen barrier")
                .unwrap();

            // User calls POST /read right between `still_unseen` and `feed::record`.
            let read_server = server.clone();
            let sid_read = sid.to_owned();
            let mut read_task = tokio::spawn(async move {
                crate::basic::sessions::mark_session_read_ordered(
                    read_server,
                    "proj".into(),
                    sid_read,
                )
                .await
            });

            // `/read` must wait behind the re-acquired delayed ticket instead of finishing before `feed::record`.
            assert!(
                tokio::time::timeout(std::time::Duration::from_millis(80), &mut read_task)
                    .await
                    .is_err(),
                "/read overtook delayed delivery between still_unseen and feed::record (is_approval={is_approval})"
            );

            release_tx.send(()).unwrap();
            let read_res = tokio::time::timeout(std::time::Duration::from_millis(500), read_task)
                .await
                .expect("/read blocked after delayed feed::record")
                .unwrap();
            assert!(read_res.is_ok(), "POST /read failed: {read_res:?}");
            assert_eq!(prod.await.unwrap(), Outcome::Sent);

            let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
            assert_eq!(unread_count(&db, sid), 0);
            assert!(!unread_count_on_disk(&server.home, server.db_id, sid));
            let feed = crate::notifications::feed::list(&db, Some(20.0), None).unwrap();
            let rows = feed["rows"].as_array().unwrap();
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0]["sessionId"], json!(sid));
            assert_eq!(rows[0]["read"], json!(true));
            assert_eq!(rows.iter().filter(|r| r["read"] != json!(true)).count(), 0);
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn suppressed_done_keeps_unread_but_holds_back_notification_broadcast() {
        let (_dir, server) = setup_ordered_server(0, "sess-suppressed");
        let mut rx = server.events.subscribe();
        let ticket = server.unread_order.reserve();
        let out = run_chat_done_inner(
            server.clone(),
            "__assistant__".into(),
            "sess-suppressed".into(),
            "claude".into(),
            Some("Watch report".into()),
            None,
            false,
            false,
            true,
            Ok(DoneDue::now()),
            ticket,
            ProducerTestBarriers::default(),
        )
        .await;
        assert_eq!(out, Outcome::Off);
        let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
        assert_eq!(unread_count(&db, "sess-suppressed"), 1);
        let ev: Value = serde_json::from_str(&rx.try_recv().unwrap()).unwrap();
        assert_eq!(ev["type"], "session:unread_changed");
        assert_eq!(ev["sessionId"], "sess-suppressed");
        let feed = crate::notifications::feed::list(&db, Some(20.0), None).unwrap();
        assert_eq!(feed["rows"].as_array().unwrap().len(), 0);
    }
    fn ended() -> TurnEnd {
        TurnEnd::default()
    }

    #[test]
    fn done_gate_waits_for_the_user() {
        let gate = DoneGate::default();
        // A turn only another chat, PPM or a schedule opened.
        assert_eq!(gate.at_turn_end(ended()).err(), Some(DoneSkip::NotAsked));
        gate.user_wrote();
        assert!(gate.at_turn_end(ended()).unwrap().still_due());
    }

    #[test]
    fn done_gate_holds_back_while_the_chat_still_has_work() {
        let gate = DoneGate::default();
        gate.user_wrote();
        assert_eq!(gate.at_turn_end(TurnEnd { queued: true, ..ended() }).err(), Some(DoneSkip::Queued));
        assert_eq!(gate.at_turn_end(TurnEnd { background: true, ..ended() }).err(), Some(DoneSkip::Background));
        assert_eq!(gate.at_turn_end(TurnEnd { card: true, ..ended() }).err(), Some(DoneSkip::Card));
        // Held back, not spent: the turn that ends the chain still notifies.
        assert!(gate.at_turn_end(ended()).is_ok());
    }

    #[test]
    fn done_gate_voids_a_waiting_one_when_the_chat_runs_again_and_keeps_the_debt() {
        let gate = DoneGate::default();
        gate.user_wrote();
        let first = gate.at_turn_end(ended()).unwrap();
        gate.ran();
        assert!(!first.still_due(), "ran again during the delay");
        let last = gate.at_turn_end(ended()).unwrap();
        assert!(last.still_due(), "the chain's last turn end is still owed");
    }

    #[test]
    fn done_gate_sends_one_per_message_of_the_user() {
        let gate = DoneGate::default();
        gate.user_wrote();
        gate.user_wrote();
        let due = gate.at_turn_end(ended()).unwrap();
        due.settle();
        assert!(!due.still_due());
        // A report from another chat after that: nothing owed.
        gate.ran();
        assert_eq!(gate.at_turn_end(ended()).err(), Some(DoneSkip::NotAsked));
        gate.user_wrote();
        assert!(gate.at_turn_end(ended()).is_ok());
    }

    #[test]
    fn done_gate_reports_an_error_stop_whoever_opened_the_turn_but_not_twice() {
        let gate = DoneGate::default();
        let stop = TurnEnd { stopped: true, ..ended() };
        let due = gate.at_turn_end(stop).unwrap();
        assert!(due.still_due());
        assert_eq!(gate.at_turn_end(TurnEnd { queued: true, ..stop }).err(), Some(DoneSkip::Queued));
        gate.ran();
        assert!(!due.still_due(), "the chat went on after all");
    }

    async fn done_with(server: &Server, sid: &str, due: Result<DoneDue, DoneSkip>) -> Outcome {
        let ticket = server.unread_order.reserve();
        run_chat_done_inner(
            server.clone(),
            "proj".into(),
            sid.into(),
            "claude".into(),
            Some("Answer".into()),
            None,
            false,
            false,
            false,
            due,
            ticket,
            ProducerTestBarriers::default(),
        )
        .await
    }

    fn feed_len(server: &Server) -> usize {
        let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
        crate::notifications::feed::list(&db, Some(20.0), None).unwrap()["rows"].as_array().unwrap().len()
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_turn_nobody_asked_for_marks_unread_and_notifies_nobody() {
        let (_dir, server) = setup_ordered_server(0, "sess-report");
        assert_eq!(done_with(&server, "sess-report", Err(DoneSkip::NotAsked)).await, Outcome::Off);
        let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
        assert_eq!(unread_count(&db, "sess-report"), 1, "the unread mark stays");
        assert_eq!(feed_len(&server), 0);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_chat_that_runs_again_during_the_delay_is_not_notified() {
        let (_dir, server) = setup_ordered_server(1, "sess-rerun");
        let gate = DoneGate::default();
        gate.user_wrote();
        let due = gate.at_turn_end(ended()).unwrap();
        let g2 = gate.clone();
        let rerun = tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            g2.ran();
        });
        assert_eq!(done_with(&server, "sess-rerun", Ok(due)).await, Outcome::Seen);
        rerun.await.unwrap();
        assert_eq!(feed_len(&server), 0);
        assert!(gate.at_turn_end(ended()).is_ok(), "still owed to the chain's end");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_sent_or_read_done_settles_the_debt() {
        let (_dir, server) = setup_ordered_server(0, "sess-sent");
        let gate = DoneGate::default();
        gate.user_wrote();
        assert_eq!(done_with(&server, "sess-sent", gate.at_turn_end(ended())).await, Outcome::Sent);
        assert_eq!(gate.at_turn_end(ended()).err(), Some(DoneSkip::NotAsked));

        let (_dir2, server) = setup_ordered_server(1, "sess-read");
        let gate = DoneGate::default();
        gate.user_wrote();
        let read = {
            let s = server.clone();
            tokio::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_millis(300)).await;
                crate::basic::sessions::mark_session_read_ordered(s, "proj".into(), "sess-read".into()).await
            })
        };
        assert_eq!(done_with(&server, "sess-read", gate.at_turn_end(ended())).await, Outcome::Seen);
        assert!(read.await.unwrap().is_ok());
        assert_eq!(gate.at_turn_end(ended()).err(), Some(DoneSkip::NotAsked), "read: nothing owed");
    }
}
