//! A line in a bound Assistant turn's Telegram draft while the turn sits in a `send_to_session` or
//! `create_session` call with `wait: true` (`assistant-telegram-wait-notes.ts`, pin `b22b8718`).
//!
//! After [`WAIT_NOTE_AFTER_MS`] the draft says whom the turn is waiting for; the line goes away
//! when the call returns (or yields to another still-running timed wait). It is an edit of the
//! turn's own draft, never a new message and never part of the final answer.
use super::{
    binding,
    redact::redact_for_telegram,
    turn_renderer::{short_tool_name, Renderer},
};
use crate::{notifications::format::truncate_text, Server};
use rusqlite::OptionalExtension;
use serde_json::Value;
use std::{
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};

/// How long a waiting call runs before the draft says so.
pub const WAIT_NOTE_AFTER_MS: u64 = 30_000;
const NAME_MAX: usize = 60;
const SEND_TO_SESSION_TOOL: &str = "send_to_session";
const CREATE_SESSION_TOOL: &str = "create_session";

pub type CancelTimer = Box<dyn FnOnce() + Send>;
pub type SetTimer = Arc<dyn Fn(Box<dyn FnOnce() + Send + 'static>, u64) -> CancelTimer + Send + Sync>;

pub struct WaitNotesDeps {
    /// Live renderers of a session's current turn, asked when the timer fires or a wait ends.
    pub renderers: Arc<dyn Fn(&str) -> Vec<Renderer> + Send + Sync>,
    /// Describes a target chat in plain text (`“Title” in project`), or `None` when unknown.
    pub describe_chat: Option<Arc<dyn Fn(&str) -> Option<String> + Send + Sync>>,
    pub after_ms: u64,
    pub set_timer: Option<SetTimer>,
}

/// Real DB lookup matching TS `realDescribe` (`assistant-telegram-wait-notes.ts:34-40`).
pub fn describe_chat_from_server(s: &Server, session_id: &str) -> Option<String> {
    let place = s.chats.card_place(session_id);
    let mut project = place.as_ref().map(|p| p.project_name.clone()).filter(|p| !p.is_empty());
    let mut title: Option<String> = None;
    if let Ok(db) = crate::storage::open_known(&s.home, Some(s.db_id)) {
        if let Ok(Some(t)) = binding::session_title(&db, session_id) {
            if !t.trim().is_empty() {
                title = Some(t);
            }
        }
        if let Ok(Some((p, t))) = db
            .query_row(
                "SELECT coalesce(project,''), title FROM chat_sessions WHERE id=?1",
                [session_id],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
            )
            .optional()
        {
            if project.is_none() && !p.is_empty() {
                project = Some(p);
            }
            if title.is_none() && !t.trim().is_empty() {
                title = Some(t);
            }
        }
        if title.is_none() {
            if let Ok(Some(t)) = db
                .query_row("SELECT title FROM assistant_sessions WHERE id=?1", [session_id], |r| r.get::<_, String>(0))
                .optional()
            {
                if !t.trim().is_empty() {
                    title = Some(t);
                }
            }
        }
    }
    let clean_title = title?
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if clean_title.is_empty() {
        return None;
    }
    let name = format!("“{}”", truncate_text(&redact_for_telegram(&clean_title), NAME_MAX));
    match project.filter(|p| !p.is_empty()) {
        Some(p) => Some(format!("{name} in {}", truncate_text(&redact_for_telegram(&p), NAME_MAX))),
        None => Some(name),
    }
}

struct Pending {
    tool_use_id: String,
    token: u64,
    session_id: String,
    cancel: Option<CancelTimer>,
    /// The line shown for it, once its timer fired.
    note: Option<String>,
}

struct Inner {
    deps: Mutex<WaitNotesDeps>,
    /// Ordered by insertion so `rev()` picks the most recently started still-active wait.
    pending: Mutex<Vec<Pending>>,
    seq: AtomicU64,
}

#[derive(Clone)]
pub struct AssistantTelegramWaitNotes(Arc<Inner>);

impl AssistantTelegramWaitNotes {
    pub fn new(deps: WaitNotesDeps) -> Self {
        Self(Arc::new(Inner {
            deps: Mutex::new(deps),
            pending: Mutex::default(),
            seq: AtomicU64::new(1),
        }))
    }

    pub fn set_describe_chat(&self, f: Arc<dyn Fn(&str) -> Option<String> + Send + Sync>) {
        self.0.deps.lock().unwrap().describe_chat = Some(f);
    }

    #[cfg(test)]
    pub fn set_after_ms(&self, ms: u64) {
        self.0.deps.lock().unwrap().after_ms = ms;
    }

    /// A tool call started in a bound session's turn; a waiting session tool is timed.
    pub fn tool_started(&self, session_id: &str, event: &Value) {
        let Some(tool_use_id) = event["toolUseId"].as_str().filter(|s| !s.is_empty()) else {
            return;
        };
        let Some(tool) = event["tool"].as_str().or(event["name"].as_str()) else {
            return;
        };
        let name = short_tool_name(tool);
        if name != SEND_TO_SESSION_TOOL && name != CREATE_SESSION_TOOL {
            return;
        }
        // Claude hands the tool its arguments as `input`; Codex wraps them (`{ server, tool, arguments }`).
        let raw = &event["input"];
        let input = if raw.get("arguments").is_some_and(Value::is_object) {
            &raw["arguments"]
        } else {
            raw
        };
        if input["wait"] != Value::Bool(true) {
            return;
        }
        let target = (name == SEND_TO_SESSION_TOOL)
            .then(|| input["session_id"].as_str().map(str::to_owned))
            .flatten();
        let token = self.0.seq.fetch_add(1, Ordering::Relaxed);
        let (after_ms, set_timer) = {
            let d = self.0.deps.lock().unwrap();
            (d.after_ms, d.set_timer.clone())
        };
        {
            let mut list = self.0.pending.lock().unwrap();
            if list.iter().any(|p| p.tool_use_id == tool_use_id) {
                return;
            }
            list.push(Pending {
                tool_use_id: tool_use_id.to_owned(),
                token,
                session_id: session_id.to_owned(),
                cancel: None,
                note: None,
            });
        }
        let me = self.clone();
        let id_owned = tool_use_id.to_owned();
        let fire = Box::new(move || me.on_timer(&id_owned, token, target.as_deref()));
        let cancel: CancelTimer = match set_timer {
            Some(custom) => custom(fire, after_ms),
            None => {
                let handle = tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(after_ms)).await;
                    fire();
                })
                .abort_handle();
                Box::new(move || handle.abort())
            }
        };
        let mut list = self.0.pending.lock().unwrap();
        if let Some(entry) = list.iter_mut().find(|p| p.tool_use_id == tool_use_id && p.token == token) {
            entry.cancel = Some(cancel);
        } else {
            // Cancelled before the timer was stored (e.g. instant tool_ended).
            drop(list);
            cancel();
        }
    }

    fn on_timer(&self, tool_use_id: &str, token: u64, target: Option<&str>) {
        // Confirm still pending before touching DB or renderers.
        let active = self
            .0
            .pending
            .lock()
            .unwrap()
            .iter()
            .any(|p| p.tool_use_id == tool_use_id && p.token == token);
        if !active {
            return;
        }
        let note = self.note_for(target);
        let session_id = {
            let mut list = self.0.pending.lock().unwrap();
            let Some(entry) = list.iter_mut().find(|p| p.tool_use_id == tool_use_id && p.token == token) else {
                return;
            };
            entry.note = Some(note.clone());
            entry.session_id.clone()
        };
        let renderers = (self.0.deps.lock().unwrap().renderers)(&session_id);
        for r in renderers {
            r.waiting(Some(note.clone()));
        }
    }

    /// A tool call returned: its note goes, or gives way to that of another wait still running.
    pub fn tool_ended(&self, tool_use_id: Option<&str>) {
        let Some(id) = tool_use_id.filter(|s| !s.is_empty()) else {
            return;
        };
        let (removed, next_note) = {
            let mut list = self.0.pending.lock().unwrap();
            let Some(pos) = list.iter().position(|p| p.tool_use_id == id) else {
                return;
            };
            let entry = list.remove(pos);
            let next = if entry.note.is_some() {
                list.iter()
                    .rev()
                    .find(|p| p.session_id == entry.session_id && p.note.is_some())
                    .and_then(|p| p.note.clone())
            } else {
                None
            };
            (entry, next)
        };
        if let Some(cancel) = removed.cancel {
            cancel();
        }
        if removed.note.is_none() {
            return;
        }
        let renderers = (self.0.deps.lock().unwrap().renderers)(&removed.session_id);
        for r in renderers {
            r.waiting(next_note.clone());
        }
    }

    /// The turn is over: nothing of it is timed any more (its renderers finish without the note).
    pub fn turn_ended(&self, session_id: &str) {
        let cancels: Vec<CancelTimer> = {
            let mut list = self.0.pending.lock().unwrap();
            let mut out = Vec::new();
            let mut i = 0;
            while i < list.len() {
                if list[i].session_id == session_id {
                    if let Some(c) = list.remove(i).cancel {
                        out.push(c);
                    }
                } else {
                    i += 1;
                }
            }
            out
        };
        for cancel in cancels {
            cancel();
        }
    }

    pub fn renamed(&self, old_id: &str, new_id: &str) {
        for entry in self.0.pending.lock().unwrap().iter_mut() {
            if entry.session_id == old_id {
                entry.session_id = new_id.to_owned();
            }
        }
    }

    #[allow(dead_code)]
    pub fn clear(&self) {
        let cancels: Vec<CancelTimer> = {
            let mut list = self.0.pending.lock().unwrap();
            list.drain(..).filter_map(|p| p.cancel).collect()
        };
        for cancel in cancels {
            cancel();
        }
    }

    fn note_for(&self, target: Option<&str>) -> String {
        let describe = self.0.deps.lock().unwrap().describe_chat.clone();
        let who = target.and_then(|t| describe.as_ref().and_then(|f| f(t)));
        match who {
            Some(who) => format!("Waiting for the chat {who} to answer…"),
            None => "Waiting for another chat to answer…".to_owned(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assistant::telegram::{
        client::fake::{unthrottled, Fake},
        send_queue::{Options, SendQueue},
        state::{State, Store},
        turn_renderer::Deps as RenderDeps,
    };
    use serde_json::json;

    #[tokio::test]
    async fn wait_notes_show_chat_name_and_fall_back_across_overlapping_waits() {
        let fake = Fake::new();
        let queue = SendQueue::new(
            Arc::new(unthrottled(&fake)),
            Options { can_send: Arc::new(|_| true), scale: |_| Duration::ZERO },
        );
        let renderer = Renderer::new(RenderDeps {
            queue: queue.clone(),
            state: Store::new(State::default(), Arc::new(|_| {})),
            chat_id: "5".into(),
            origin: "telegram".into(),
            show_tool_calls: Arc::new(|| true),
            on_delivered: None,
            on_message: None,
            on_final: None,
            now_ms: Arc::new(|| 0),
            prime_paths: None,
            silent: None,
        });
        renderer.start();
        queue.when_idle().await;

        let callbacks: Arc<Mutex<Vec<(u64, Box<dyn FnOnce() + Send + 'static>)>>> = Arc::default();
        let cb_ref = callbacks.clone();
        let r_ref = renderer.clone();
        let notes = AssistantTelegramWaitNotes::new(WaitNotesDeps {
            renderers: Arc::new(move |sid| if sid == "s2" || sid == "s1" { vec![r_ref.clone()] } else { vec![] }),
            describe_chat: Some(Arc::new(|id| match id {
                "target-1" => Some("“Deploy” in demo".into()),
                _ => None,
            })),
            after_ms: WAIT_NOTE_AFTER_MS,
            set_timer: Some(Arc::new(move |f, ms| {
                cb_ref.lock().unwrap().push((ms, f));
                Box::new(|| {})
            })),
        });

        // Non-waiting calls and unrelated tools are ignored.
        notes.tool_started("s1", &json!({"tool":"send_to_session","toolUseId":"t0","input":{"session_id":"target-1","wait":false}}));
        notes.tool_started("s1", &json!({"tool":"Bash","toolUseId":"t_bash","input":{"wait":true}}));
        assert!(callbacks.lock().unwrap().is_empty());

        // Claude shape send_to_session + Codex shape create_session.
        notes.tool_started("s1", &json!({"tool":"mcp__ppm-sessions__send_to_session","toolUseId":"t1","input":{"session_id":"target-1","wait":true}}));
        notes.tool_started("s1", &json!({"tool":"ppm_sessions:create_session","toolUseId":"t2","input":{"server":"ppm-sessions","arguments":{"wait":true}}}));
        notes.renamed("s1", "s2");
        assert_eq!(callbacks.lock().unwrap().len(), 2);

        // Fire first timer -> names target chat on draft.
        let (_, f1) = callbacks.lock().unwrap().remove(0);
        f1();
        queue.when_idle().await;
        assert_eq!(
            fake.sent("editMessageText").last().unwrap()["text"],
            "⏳ <i>Waiting for the chat “Deploy” in demo to answer…</i> …"
        );

        // Fire second timer -> switches to generic create_session wait line.
        let (_, f2) = callbacks.lock().unwrap().remove(0);
        f2();
        queue.when_idle().await;
        assert_eq!(
            fake.sent("editMessageText").last().unwrap()["text"],
            "⏳ <i>Waiting for another chat to answer…</i> …"
        );

        // Second wait ends -> falls back to still-running first wait.
        notes.tool_ended(Some("t2"));
        queue.when_idle().await;
        assert_eq!(
            fake.sent("editMessageText").last().unwrap()["text"],
            "⏳ <i>Waiting for the chat “Deploy” in demo to answer…</i> …"
        );

        // First wait ends -> waiting line disappears.
        notes.tool_ended(Some("t1"));
        queue.when_idle().await;
        assert_eq!(fake.sent("editMessageText").last().unwrap()["text"], "…");

        // Final answer never includes the waiting line.
        renderer.text("All set");
        renderer.finish("");
        queue.when_idle().await;
        assert_eq!(fake.sent("editMessageText").last().unwrap()["text"], "All set");
    }
}
