//! One turn of PPM's own work in a chat (TS `chatService.sendMessage` from the group chat, the schedule runner and
//! the agent proxy): the message goes to the chat actor every browser chat uses, with a server-set origin that keeps
//! the turn out of everything the TS socket would not see (`assistant::full_mode::internal_origin`), and is read
//! back to its `done`. See `docs/design/sdk-host-turns-b.md` → The change.
use super::socket::DeliveryChat;
use serde_json::{json, Value};
use std::future::Future;
use std::time::Duration;
use tokio::sync::broadcast::error::{RecvError, TryRecvError};

/// Which internal caller runs the turn. Never set from a client: the WS and HTTP doors strip `_internalOrigin`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Origin {
    GroupChat,
    Scheduler,
    Proxy,
}

impl Origin {
    fn as_str(self) -> &'static str {
        match self {
            Self::GroupChat => "group-chat",
            Self::Scheduler => "scheduler",
            Self::Proxy => "proxy",
        }
    }
}

/// What one internal message asks of the chat. `max_turns`, `one_m_context` and `no_ppm_tools` apply only when the message
/// opens a CLI (TS `existingStream`); a warm CLI takes the message as it is.
#[derive(Clone, Debug)]
pub(crate) struct Request {
    pub content: String,
    pub origin: Origin,
    pub mode: Option<String>,
    pub model: Option<String>,
    pub max_turns: Option<u64>,
    pub one_m_context: Option<bool>,
    pub no_ppm_tools: bool,
}

impl Request {
    pub(crate) fn new(content: impl Into<String>, origin: Origin) -> Self {
        Self { content: content.into(), origin, mode: None, model: None, max_turns: None, one_m_context: None, no_ppm_tools: false }
    }

    /// The message the actor receives. Queued behind a turn already running (`priority: later`), never steered into it.
    pub(crate) fn message(&self, client: &str) -> Value {
        let mut m = json!({
            "type": "message",
            "clientMessageId": client,
            "content": self.content,
            "priority": "later",
            "_internalOrigin": self.origin.as_str(),
        });
        if let Some(mode) = &self.mode {
            m["permissionMode"] = json!(mode);
        }
        if let Some(model) = &self.model {
            m["model"] = json!(model);
        }
        if let Some(n) = self.max_turns {
            m["_maxTurns"] = json!(n);
        }
        if let Some(on) = self.one_m_context {
            m["_oneMContext"] = json!(on);
        }
        if self.no_ppm_tools {
            m["_noPpmTools"] = json!(true);
        }
        m
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Outcome {
    /// The turn began (its `turn_started` came).
    pub started: bool,
    /// That turn's id, when the provider named it.
    pub turn_id: Option<String>,
    pub ok: bool,
    /// The top-level text after the turn's last tool call.
    pub text: String,
    pub error: Option<String>,
    pub subtype: Option<String>,
    pub cost_usd: Option<f64>,
    pub context_window_pct: Option<f64>,
    pub num_turns: Option<u64>,
    pub timed_out: bool,
    pub stopped: bool,
    /// The turn's token split from `done` (`basic::turn_usage::record`).
    pub usage: Option<Value>,
}

/// How long a turn may take: overall, before its first output (`first_event`), and between two events once it has
/// output (`idle`). Each one cancels the turn when it runs out.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Limits {
    pub total: Duration,
    pub first_event: Option<Duration>,
    pub idle: Option<Duration>,
}

impl From<Duration> for Limits {
    fn from(total: Duration) -> Self {
        Self { total, first_event: None, idle: None }
    }
}

/// Events that show the provider answering, as opposed to PPM's own bookkeeping.
fn is_output(kind: &str) -> bool {
    matches!(kind, "text" | "thinking" | "tool_use" | "tool_result" | "done" | "error" | "approval_request")
}

/// Where this message stands in the chat, read from the actor's own events about it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Bind {
    /// Not taken yet: whatever the chat runs now is another message's turn.
    Waiting,
    /// The actor is running this message's turn.
    Ours,
}

#[derive(Clone, Copy)]
enum Step {
    /// Another message's event, or one from outside any turn (a PPM card, a mode change, sent from another thread).
    Skip,
    /// The actor refused this message.
    Failed,
    /// This message's turn begins with the next event.
    Ours,
}

impl Bind {
    /// The actor names this message in two events: `message_accepted` when it takes it in, saying whether it waits in
    /// the queue behind a running turn (`queued`, sent for internal messages only), and `user_message` when it takes it
    /// from the queue. Its turn begins at the first that is not queued. Nothing else decides it: events other threads
    /// send into the chat can land anywhere between. An internal message is `priority: later`, so it is never steered
    /// into another message's turn.
    fn next(self, event: &Value, client: &str) -> Step {
        if event["clientMessageId"] != client {
            return Step::Skip;
        }
        match event["type"].as_str() {
            Some("error") => Step::Failed,
            Some("user_message") => Step::Ours,
            Some("message_accepted") if event["queued"] != true => Step::Ours,
            _ => Step::Skip,
        }
    }
}

/// Another turn begins here, or another message is steered into this one. Read after a lag, nothing that follows can be
/// told apart from this turn's: its own `done` may have been among the events missed. A turn the actor opens without a
/// message names none (an ACP auto-continue's `user_message`, a turn the CLI starts itself under the SDK host), so a
/// missing id counts as another's; so does this message's own prompt when the CLI's hook did not bind it, which only
/// ends a turn a lag already failed a little earlier.
fn another_turn_begins(event: &Value, client: &str) -> bool {
    match event["type"].as_str() {
        Some("user_message" | "turn_started") => event["clientMessageId"] != client,
        Some("message_accepted") => event["clientMessageId"].as_str().is_some_and(|c| c != client) && event["queued"] != true,
        _ => false,
    }
}

fn queued(queue: &Value, client: &str) -> bool {
    queue.as_array().is_some_and(|q| q.iter().any(|e| e["clientMessageId"] == client))
}

/// The chat is busy or holds this message in its queue (a paused queue included): its turn is still to come.
fn waits_its_turn(state: &Value, client: &str) -> bool {
    state["phase"].as_str().unwrap_or("idle") != "idle" || queued(&state["queue"], client)
}

/// Stop or time out. This message's own turn is cancelled; a message still waiting is withdrawn, so the turn running in
/// front of it (someone else's) goes on and this one never starts.
fn end_early(chat: &DeliveryChat, client: &str, bind: Bind) {
    if bind == Bind::Ours {
        let _ = chat.submit(json!({"type":"cancel"}));
    } else {
        chat.withdraw(client);
    }
}

/// The reader of the chat's events fell behind and some were dropped; the answer may be missing part of the turn.
const LAGGED: &str = "PPM lagged behind this chat's events and may have missed part of the turn";

/// How long a message sent to an idle chat may sit before the turn starts; past it PPM did not start the turn.
const START_GUARD: Duration = Duration::from_secs(15);

/// Sends `request` into `chat` and reads its turn to the end. `on_text` gets each top-level text piece as it streams;
/// `stop` resolving ends it (Stop, a schedule's timeout handled by the caller, the proxy's limit), and so does `timeout`:
/// its own turn is cancelled, and a message still waiting behind another turn is withdrawn (`end_early`).
pub(crate) async fn run(
    chat: &DeliveryChat,
    request: &Request,
    limits: impl Into<Limits>,
    mut on_text: impl FnMut(&str),
    stop: impl Future<Output = ()>,
) -> Outcome {
    let limits = limits.into();
    let timeout = limits.total;
    let client = uuid::Uuid::new_v4().to_string();
    let mut events = chat.events();
    let mut out = Outcome::default();
    if let Err(e) = chat.submit(request.message(&client)) {
        out.error = Some(format!("PPM chat failed: {e}"));
        return out;
    }
    let (mut text, mut last_error) = (String::new(), None::<String>);
    let deadline = tokio::time::sleep(timeout);
    let guard = tokio::time::sleep(START_GUARD);
    // Once the turn is this message's: the first-event limit until its first output, then the idle limit, re-armed on
    // every event.
    let far = Duration::from_secs(365 * 24 * 3600);
    let quiet = tokio::time::sleep(far);
    tokio::pin!(deadline, guard, stop, quiet);
    let (mut stop_done, mut answered) = (false, false);
    // The reader fell more than the chat's 512 buffered events behind during this message's turn (or as it began), so
    // what it missed may have been the turn's. A lag before the message was taken lost only other turns' events.
    let mut lagged = false;
    // It fell behind before its turn: if the guard then finds nothing, that is why.
    let mut lagged_waiting = false;
    let mut bind = Bind::Waiting;
    // Events read ahead after a lag, this turn's, handled before the channel's next.
    let mut pending: std::collections::VecDeque<Value> = std::collections::VecDeque::new();
    loop {
        tokio::select! {
            event = async {
                match pending.pop_front() {
                    Some(e) => Ok(e),
                    None => events.recv().await,
                }
            } => {
                let event = match event {
                    Ok(e) => e,
                    Err(RecvError::Lagged(_)) => {
                        guard.as_mut().reset(tokio::time::Instant::now() + START_GUARD);
                        if bind != Bind::Ours && chat.taken().as_deref() == Some(client.as_str()) {
                            // The actor took this message. `taken` is written after the event that starts its turn
                            // (`message_accepted` or `user_message`) went out, so that event is still in the channel, with
                            // the end of the turn in front before it, or it was dropped with everything older. Read what
                            // is there: the turn is what follows that event, or, without it, all of it.
                            let mut window = Vec::new();
                            loop {
                                match events.try_recv() {
                                    Ok(e) => window.push(e),
                                    // Dropped again: what is left is newer than what was read.
                                    Err(TryRecvError::Lagged(_)) => window.clear(),
                                    Err(_) => break,
                                }
                            }
                            match window.iter().position(|e| matches!(bind.next(e, &client), Step::Ours)) {
                                Some(start) => pending.extend(window.drain(start + 1..)),
                                None => {
                                    pending.extend(window);
                                    lagged = true;
                                }
                            }
                            bind = Bind::Ours;
                            if let Some(first) = limits.first_event {
                                quiet.as_mut().reset(tokio::time::Instant::now() + first);
                            }
                        } else if bind == Bind::Ours {
                            lagged = true;
                            // The actor has taken another message since: this turn's end and the next turn's start may
                            // both be among what was missed, so nothing read from here on is surely this turn's.
                            if chat.taken().as_deref() != Some(client.as_str()) {
                                out.error = Some(last_error.unwrap_or_else(|| LAGGED.into()));
                                break;
                            }
                        } else {
                            lagged_waiting = true;
                        }
                        continue;
                    }
                    Err(RecvError::Closed) => {
                        out.error = Some(last_error.unwrap_or_else(|| "The turn ended without a result".into()));
                        break;
                    }
                };
                // Which turn an event belongs to is told by this message's id, never by order: another message can
                // run first (a person's, Telegram's, another internal run's), and with the SDK host on a turn is
                // named only by the CLI's prompt hook, which not every CLI calls.
                if bind != Bind::Ours {
                    match bind.next(&event, &client) {
                        Step::Skip => {}
                        Step::Failed => {
                            out.error = Some(event["message"].as_str().unwrap_or("PPM reported an error").to_owned());
                            break;
                        }
                        Step::Ours => {
                            bind = Bind::Ours;
                            if let Some(first) = limits.first_event {
                                quiet.as_mut().reset(tokio::time::Instant::now() + first);
                            }
                        }
                    }
                    continue;
                }
                // Once events were missed this turn's `done` may be gone, so the next turn's start is where reading ends.
                // Not before: without a lag a message sent with `now` is steered into this turn and answered in it. The
                // actor notes every turn it opens as what it took last, also one that sends no event (the CLI carrying
                // on after a background task), so that is asked first, at every event; the start events are a second net.
                if lagged && (chat.taken().as_deref() != Some(client.as_str()) || another_turn_begins(&event, &client)) {
                    out.error = Some(last_error.unwrap_or_else(|| LAGGED.into()));
                    break;
                }
                if event["type"] == "turn_started" && event["clientMessageId"] == client.as_str() {
                    out.started = true;
                    out.turn_id = event["turnId"].as_str().filter(|t| !t.is_empty()).map(str::to_owned);
                    continue;
                }
                if is_output(event["type"].as_str().unwrap_or("")) {
                    answered = true;
                }
                if answered {
                    let next = limits.idle.unwrap_or(far);
                    quiet.as_mut().reset(tokio::time::Instant::now() + next);
                }
                if !event["parentToolUseId"].is_null() {
                    continue;
                }
                match event["type"].as_str() {
                    Some("text") => {
                        let piece = event["content"].as_str().unwrap_or("");
                        on_text(piece);
                        text.push_str(piece);
                    }
                    Some("tool_use") => text.clear(),
                    Some("error") => last_error = Some(event["message"].as_str().unwrap_or("PPM reported an error").to_owned()),
                    Some("done") => {
                        let subtype = event["resultSubtype"].as_str().unwrap_or("success").to_owned();
                        out.ok = last_error.is_none() && subtype == "success" && !out.stopped && !lagged;
                        out.error = last_error
                            .clone()
                            .or_else(|| (subtype != "success").then(|| format!("The turn ended with {subtype}")))
                            .or_else(|| lagged.then(|| LAGGED.to_owned()));
                        out.cost_usd = event["costUsd"].as_f64();
                        out.context_window_pct = event["contextWindowPct"].as_f64();
                        out.num_turns = event["numTurns"].as_u64();
                        out.usage = event.get("usage").filter(|u| u.is_object()).cloned();
                        out.subtype = Some(subtype);
                        break;
                    }
                    Some("phase_changed") if event["phase"] == "idle" => {
                        let ended = if lagged { LAGGED } else { "The turn ended without a result" };
                        out.error = Some(last_error.unwrap_or_else(|| ended.into()));
                        break;
                    }
                    _ => {}
                }
            }
            _ = &mut quiet, if bind == Bind::Ours && (limits.first_event.is_some() || (answered && limits.idle.is_some())) => {
                let _ = chat.submit(json!({"type":"cancel"}));
                out.timed_out = true;
                out.error = Some(if answered {
                    format!("Agent stalled for {}s mid-answer", limits.idle.unwrap_or_default().as_secs())
                } else {
                    format!("Agent produced no output within {}s — check the provider's account is still signed in", limits.first_event.unwrap_or_default().as_secs())
                });
                break;
            }
            _ = &mut deadline => {
                end_early(chat, &client, bind);
                out.timed_out = true;
                out.error = Some(format!("No answer after {} s", timeout.as_secs()));
                break;
            }
            _ = &mut stop, if !stop_done => {
                stop_done = true;
                out.stopped = true;
                end_early(chat, &client, bind);
                if bind != Bind::Ours {
                    out.error = Some("Stopped".into());
                    break;
                }
            }
            // Before its turn; or in it after the reader lagged, when its `done` may be what was missed.
            _ = &mut guard, if bind != Bind::Ours || lagged => {
                // Waiting behind another turn, or in the queue, is not "PPM did not start it": look again later.
                if waits_its_turn(&chat.state(), &client) {
                    guard.as_mut().reset(tokio::time::Instant::now() + START_GUARD);
                    continue;
                }
                if bind != Bind::Ours {
                    chat.withdraw(&client);
                }
                let why = if lagged || lagged_waiting { LAGGED } else { "PPM did not start the turn" };
                out.error = Some(last_error.unwrap_or_else(|| why.into()));
                break;
            }
        }
    }
    out.text = text.trim().to_owned();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn message_carries_origin_and_options_only_when_set() {
        let mut r = Request::new("hi", Origin::Scheduler);
        let m = r.message("c1");
        assert_eq!(m["_internalOrigin"], "scheduler");
        assert_eq!(m["priority"], "later");
        assert!(m.get("permissionMode").is_none() && m.get("model").is_none());
        assert!(m.get("_maxTurns").is_none() && m.get("_oneMContext").is_none() && m.get("_noPpmTools").is_none());
        r.mode = Some("plan".into());
        r.model = Some("claude-haiku-4-5".into());
        r.max_turns = Some(7);
        r.one_m_context = Some(false);
        r.no_ppm_tools = true;
        let m = r.message("c2");
        assert_eq!(m["permissionMode"], "plan");
        assert_eq!(m["model"], "claude-haiku-4-5");
        assert_eq!(m["_maxTurns"], 7);
        assert_eq!(m["_oneMContext"], false);
        assert_eq!(m["_noPpmTools"], true);
        assert_eq!(Request::new("x", Origin::GroupChat).message("c")["_internalOrigin"], "group-chat");
        assert_eq!(Request::new("x", Origin::Proxy).message("c")["_internalOrigin"], "proxy");
    }
}
