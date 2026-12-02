//! Shared types and helpers for PPM Tasks on Telegram (`assistant-telegram-task-common.ts`).
use super::{
    card_format::one_line,
    redact::redact_for_telegram,
    send_queue::{edit_message_task, SendQueue, SendTaskOptions},
};
use crate::notifications::format::truncate_text;
use serde_json::{json, Value};

/// Said when a press names a deck or card PPM no longer holds (a restart, or evicted).
pub const GONE_TOAST: &str = "This list is no longer open — send /tasks again.";

/// A PPM Tasks button press (`TaskPress` in `assistant-telegram-actions.ts`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskPress {
    /// Deck id, created-card id, card id (for `undo_history`), or armed prompt id (`about_cancel`).
    pub ref_id: String,
    pub op: TaskOp,
    pub task_id: Option<String>,
    pub status_id: Option<String>,
    pub project_key: Option<String>,
    pub field: Option<TaskField>,
    pub value: Option<String>,
    pub history_id: Option<i64>,
}

impl TaskPress {
    pub fn op(ref_id: impl Into<String>, op: TaskOp) -> Self {
        Self {
            ref_id: ref_id.into(),
            op,
            task_id: None,
            status_id: None,
            project_key: None,
            field: None,
            value: None,
            history_id: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskOp {
    Status,
    Tell,
    Later,
    Undo,
    Next,
    Prev,
    NextPage,
    Position,
    Filter,
    Children,
    Back,
    Menu,
    Set,
    UndoCreated,
    UndoHistory,
    About,
    Ask,
    AboutCancel,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskField {
    Urgency,
    Importance,
    Due,
}

impl TaskField {
    pub fn as_str(self) -> &'static str {
        match self {
            TaskField::Urgency => "urgency",
            TaskField::Importance => "importance",
            TaskField::Due => "due",
        }
    }
}

/// Plain button text (Telegram shows it as typed, no HTML): whitespace collapsed, redacted, and cut short.
pub fn button_text(text: &str, max: usize) -> String {
    truncate_text(&redact_for_telegram(&one_line(text)), max)
}

/// Edits a task card in place; a newer edit of the same message replaces one still waiting.
pub fn edit_card(queue: &SendQueue, chat_id: &str, message_id: i64, html: String, rows: Vec<Value>) {
    let mut opts = SendTaskOptions::new("task card");
    opts.key = Some(format!("task-card:{chat_id}:{message_id}"));
    opts.final_ = true;
    let markup = Some(json!({"inline_keyboard": rows}));
    queue.enqueue(chat_id, edit_message_task(chat_id, message_id, html, markup, opts, true));
}
