//! One turn of PPM's own work in a chat (TS `chatService.sendMessage` from the group chat, the schedule runner and
//! the agent proxy): the message goes to the chat actor every browser chat uses, with a server-set origin that keeps
//! the turn out of everything the TS socket would not see (`assistant::full_mode::internal_origin`), and is read
//! back to its `done`. See `docs/design/sdk-host-turns-b.md` → The change.
use super::socket::DeliveryChat;
use serde_json::{json, Value};
use std::future::Future;
use std::time::Duration;
use tokio::sync::broadcast::error::RecvError;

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

/// How long a message sent to an idle chat may sit before the turn starts; past it PPM did not start the turn.
const START_GUARD: Duration = Duration::from_secs(15);

/// Sends `request` into `chat` and reads its turn to the end. `on_text` gets each top-level text piece as it streams;
/// `stop` resolving sends `cancel` (Stop, a schedule's timeout handled by the caller, the proxy's limit). `timeout` cancels too.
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
    let idle_at_send = chat.state()["phase"].as_str().unwrap_or("idle") == "idle";
    let mut out = Outcome::default();
    if let Err(e) = chat.submit(request.message(&client)) {
        out.error = Some(format!("PPM chat failed: {e}"));
        return out;
    }
    let (mut text, mut last_error) = (String::new(), None::<String>);
    let deadline = tokio::time::sleep(timeout);
    let guard = tokio::time::sleep(START_GUARD);
    // Before the first output this is the first-event limit; after it, the idle limit, re-armed on every event.
    let far = Duration::from_secs(365 * 24 * 3600);
    let quiet = tokio::time::sleep(limits.first_event.unwrap_or(far));
    tokio::pin!(deadline, guard, stop, quiet);
    let (mut stop_done, mut answered, mut foreign) = (false, false, false);
    loop {
        tokio::select! {
            event = events.recv() => {
                let event = match event {
                    Ok(e) => e,
                    Err(RecvError::Lagged(_)) => continue,
                    Err(RecvError::Closed) => {
                        out.error = Some(last_error.unwrap_or_else(|| "The turn ended without a result".into()));
                        break;
                    }
                };
                // The turn's events are this message's once its `turn_started` names it. Sent to an idle chat they are
                // from the start, unless another message's turn starts first: a CLI that does not call the prompt hook
                // names no turn, and a turn can end before it starts (Claude Code no longer has the chat's history).
                // The reference's generator yields every event of the turn either way.
                if !out.started {
                    let ours = event["clientMessageId"] == client.as_str();
                    match event["type"].as_str() {
                        Some("turn_started") if ours => {
                            out.started = true;
                            foreign = false;
                            continue;
                        }
                        Some("error") if ours => {
                            out.error = Some(event["message"].as_str().unwrap_or("PPM reported an error").to_owned());
                            break;
                        }
                        Some("turn_started") => {
                            // What came before was not this message's.
                            foreign = true;
                            text.clear();
                            last_error = None;
                            answered = false;
                            continue;
                        }
                        Some("done") if foreign => {
                            foreign = false;
                            continue;
                        }
                        _ if foreign || !idle_at_send => continue,
                        _ => {}
                    }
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
                        out.ok = last_error.is_none() && subtype == "success" && !out.stopped;
                        out.error = last_error.clone().or_else(|| (subtype != "success").then(|| format!("The turn ended with {subtype}")));
                        out.cost_usd = event["costUsd"].as_f64();
                        out.context_window_pct = event["contextWindowPct"].as_f64();
                        out.num_turns = event["numTurns"].as_u64();
                        out.usage = event.get("usage").filter(|u| u.is_object()).cloned();
                        out.subtype = Some(subtype);
                        break;
                    }
                    Some("phase_changed") if event["phase"] == "idle" => {
                        out.error = Some(last_error.unwrap_or_else(|| "The turn ended without a result".into()));
                        break;
                    }
                    _ => {}
                }
            }
            _ = &mut quiet, if limits.first_event.is_some() || (answered && limits.idle.is_some()) => {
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
                let _ = chat.submit(json!({"type":"cancel"}));
                out.timed_out = true;
                out.error = Some(format!("No answer after {} s", timeout.as_secs()));
                break;
            }
            _ = &mut stop, if !stop_done => {
                stop_done = true;
                out.stopped = true;
                // A turn not begun yet would start after the cancel; it is still cancelled once it does.
                let _ = chat.submit(json!({"type":"cancel"}));
                if !out.started {
                    out.error = Some("Stopped".into());
                    break;
                }
            }
            _ = &mut guard, if !out.started && !answered && idle_at_send => {
                out.error = Some(last_error.unwrap_or_else(|| "PPM did not start the turn".into()));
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
