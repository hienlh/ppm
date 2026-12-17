//! PPM's own wakes of a chat, and the one it sends when a background task ended and the chat's Claude CLI could not
//! answer it (ppm/371).
//!
//! A task that ends a moment before a turn's last message makes the CLI open a follow-up turn of its own right after
//! the turn's `result`. By then PPM has parked that CLI, and a parked CLI that writes turn output is closed
//! (`claude_warm::idle_wait`, `idle_output`), so the follow-up died with nobody told. The chat now records every task
//! end it hears of ([`TaskEnd`]) and, when PPM closes or cuts a CLI that was answering one, sends the chat a note saying
//! which tasks ended, how, and the last lines of their output ([`background_message`]).
//!
//! Every wake PPM sends a chat by itself (this one, the memory guard's, the stall and wait-chain wakes) is kept in a
//! short log ([`record`], [`recent`]) that the PPM Assistant's `background_work` tool reads, and that caps the
//! background wakes per chat ([`MAX_BACKGROUND_WAKES_PER_HOUR`]).
use serde_json::{json, Value};
use std::{
    collections::VecDeque,
    io::{Read, Seek, SeekFrom},
    sync::{LazyLock, Mutex},
};

/// Task ends kept per chat until the next turn that a message starts.
pub(crate) const MAX_TASK_ENDS: usize = 20;
/// Output lines quoted per task.
pub(crate) const TAIL_LINES: usize = 12;
/// Characters quoted per task, at most (the last ones are kept).
pub(crate) const TAIL_CHARS: usize = 2000;
/// Bytes read from the end of an output file to find its last lines.
const TAIL_READ_BYTES: u64 = 16 * 1024;
/// A command is named by its first characters.
const COMMAND_CHARS: usize = 200;
/// Background wakes sent to one chat per hour, at most: past it PPM only logs, and the chat's manager hears of the end
/// through the unanswered-wake alert.
pub(crate) const MAX_BACKGROUND_WAKES_PER_HOUR: usize = 6;
const HOUR_MS: i64 = 60 * 60_000;
/// Wakes the log keeps, newest last.
pub(crate) const WAKE_LOG_SIZE: usize = 100;

/// A background task of the chat's CLI that ended, as its `task_notification` said.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct TaskEnd {
    pub task_id: String,
    /// `completed`, `failed` or `stopped`.
    pub status: String,
    /// The CLI's one-line summary ("Background command \"…\" failed with exit code 1").
    pub summary: String,
    pub output_file: String,
    /// The command, when the shell bar knew it.
    pub command: String,
    pub at: i64,
}

/// The end a terminal `task_notification` frame reports; `None` without a task id. `command` and `known_output` come
/// from the chat's shell bar.
pub(crate) fn task_end_of(frame: &Value, command: Option<&str>, known_output: Option<&str>, now: i64) -> Option<TaskEnd> {
    let task_id = frame["task_id"].as_str().filter(|t| !t.is_empty())?;
    let output_file = frame["output_file"].as_str().filter(|o| !o.is_empty()).or(known_output).unwrap_or("");
    Some(TaskEnd {
        task_id: task_id.to_owned(),
        status: frame["status"].as_str().unwrap_or("ended").to_owned(),
        summary: frame["summary"].as_str().unwrap_or("").to_owned(),
        output_file: output_file.to_owned(),
        command: command.unwrap_or("").to_owned(),
        at: now,
    })
}

/// Keeps `end`, replacing an earlier end of the same task, and at most [`MAX_TASK_ENDS`] (the newest).
pub(crate) fn note(ends: &mut Vec<TaskEnd>, end: TaskEnd) {
    ends.retain(|e| e.task_id != end.task_id);
    ends.push(end);
    if ends.len() > MAX_TASK_ENDS {
        let extra = ends.len() - MAX_TASK_ENDS;
        ends.drain(..extra);
    }
}

/// The exit code a CLI summary names ("… failed with exit code 1", "(exit code 0)").
pub(crate) fn exit_code(summary: &str) -> Option<i64> {
    let at = summary.find("exit code ")? + "exit code ".len();
    let rest = &summary[at..];
    let end = rest.char_indices().find(|(i, c)| !(c.is_ascii_digit() || (*i == 0 && *c == '-'))).map_or(rest.len(), |(i, _)| i);
    rest[..end].parse().ok()
}

/// `text` without ANSI escape sequences (CSI `ESC [ … letter` and OSC `ESC ] … BEL`).
pub(crate) fn strip_ansi(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' {
            out.push(c);
            continue;
        }
        match chars.peek() {
            Some('[') => {
                chars.next();
                for c in chars.by_ref() {
                    if ('@'..='~').contains(&c) {
                        break;
                    }
                }
            }
            Some(']') => {
                chars.next();
                for c in chars.by_ref() {
                    if c == '\u{7}' {
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    out
}

/// The last [`TAIL_LINES`] non-empty-ended lines of `text`, at most [`TAIL_CHARS`] characters (the last ones).
pub(crate) fn tail_of(text: &str) -> String {
    let clean = strip_ansi(text).replace("\r\n", "\n").replace('\r', "\n");
    let lines: Vec<&str> = clean.trim_end().lines().collect();
    let start = lines.len().saturating_sub(TAIL_LINES);
    let joined = lines[start..].join("\n");
    let count = joined.chars().count();
    if count <= TAIL_CHARS {
        joined
    } else {
        joined.chars().skip(count - TAIL_CHARS).collect()
    }
}

/// The tail of an output file, read from its last [`TAIL_READ_BYTES`] only; `None` when it cannot be read or is empty.
pub(crate) fn read_tail(path: &str) -> Option<String> {
    if path.is_empty() {
        return None;
    }
    let mut file = std::fs::File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    let from = len.saturating_sub(TAIL_READ_BYTES);
    file.seek(SeekFrom::Start(from)).ok()?;
    let mut bytes = Vec::new();
    file.take(TAIL_READ_BYTES).read_to_end(&mut bytes).ok()?;
    let mut text = String::from_utf8_lossy(&bytes).into_owned();
    if from > 0 {
        // The first line was cut by the seek.
        text = text.split_once('\n').map_or(String::new(), |(_, rest)| rest.to_owned());
    }
    Some(tail_of(&text)).filter(|t| !t.trim().is_empty())
}

/// `HH:MM:SSZ` of a time in ms.
pub(crate) fn clock(ms: i64) -> String {
    jiff::Timestamp::from_millisecond(ms).map_or_else(|_| "?".into(), |t| t.strftime("%H:%M:%SZ").to_string())
}

fn one_line(text: &str, max: usize) -> String {
    let folded = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if folded.chars().count() <= max {
        folded
    } else {
        format!("{}…", folded.chars().take(max).collect::<String>())
    }
}

/// A command on one line, cut to its first [`COMMAND_CHARS`] characters.
pub(crate) fn clip_command(command: &str) -> String {
    one_line(command, COMMAND_CHARS)
}

/// How the task ended, in a few words: "failed, exit code 1".
fn outcome(end: &TaskEnd) -> String {
    match exit_code(&end.summary) {
        Some(code) => format!("{}, exit code {code}", end.status),
        None => end.status.clone(),
    }
}

/// The note PPM sends a chat whose CLI could not answer the end of its background tasks. `tail` reads an output file.
pub(crate) fn background_message(ends: &[TaskEnd], why: &str, tail: impl Fn(&str) -> Option<String>) -> String {
    let mut lines = vec![format!(
        "[PPM] This message was written by PPM, not by a person. Reason: a background task you started ended after your turn closed, and {why}."
    )];
    if ends.is_empty() {
        lines.push("- PPM did not hear which task it was. Check your background commands and their output files.".into());
    }
    for end in ends {
        let what = if end.command.trim().is_empty() { one_line(&end.summary, COMMAND_CHARS) } else { format!("`{}`", one_line(&end.command, COMMAND_CHARS)) };
        let what = if what.is_empty() { format!("task {}", end.task_id) } else { what };
        lines.push(format!("- {what}: {} (task {}, ended {})", outcome(end), end.task_id, clock(end.at)));
        if !end.command.trim().is_empty() && !end.summary.trim().is_empty() {
            lines.push(format!("  {}", one_line(&end.summary, 300)));
        }
        match tail(&end.output_file) {
            Some(t) => {
                lines.push(format!("  Last lines of {}:", end.output_file));
                lines.push("  ```".into());
                lines.extend(t.lines().map(|l| format!("  {l}")));
                lines.push("  ```".into());
            }
            None if !end.output_file.is_empty() => lines.push(format!("  Output file: {} (empty or unreadable)", end.output_file)),
            None => {}
        }
    }
    lines.push("Read the result and carry on with your work. If you already handled it, say so in one line.".into());
    lines.join("\n")
}

/// What PPM did about one wake of a chat.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct WakeRecord {
    pub at: i64,
    pub session_id: String,
    /// `background`, `memory`, `stall`, `wait_chain` or `owner_told`.
    pub kind: &'static str,
    /// Why, in a line.
    pub reason: String,
    /// `delivered`, `queued` (behind a running turn), or `skipped: …` / `failed: …`.
    pub outcome: String,
}

impl WakeRecord {
    pub(crate) fn to_json(&self) -> Value {
        json!({"at": self.at, "sessionId": self.session_id, "kind": self.kind, "reason": self.reason, "outcome": self.outcome})
    }
}

/// The last [`WAKE_LOG_SIZE`] wakes, oldest first.
#[derive(Default)]
pub(crate) struct WakeLog(VecDeque<WakeRecord>);

impl WakeLog {
    pub(crate) fn push(&mut self, rec: WakeRecord) {
        self.0.push_back(rec);
        while self.0.len() > WAKE_LOG_SIZE {
            self.0.pop_front();
        }
    }
    pub(crate) fn to_vec(&self) -> Vec<WakeRecord> {
        self.0.iter().cloned().collect()
    }
}

static LOG: LazyLock<Mutex<WakeLog>> = LazyLock::new(Default::default);

/// Adds a wake to the server's log.
pub(crate) fn record(rec: WakeRecord) {
    LOG.lock().unwrap_or_else(|e| e.into_inner()).push(rec);
}

/// The server's logged wakes, oldest first.
pub(crate) fn recent() -> Vec<WakeRecord> {
    LOG.lock().unwrap_or_else(|e| e.into_inner()).to_vec()
}

/// Whether one more background wake of `session` fits in its hourly cap.
pub(crate) fn background_wake_allowed(log: &[WakeRecord], session: &str, now: i64) -> bool {
    log.iter().filter(|r| r.kind == "background" && r.session_id == session && !r.outcome.starts_with("skipped") && now - r.at < HOUR_MS).count()
        < MAX_BACKGROUND_WAKES_PER_HOUR
}

#[cfg(test)]
#[path = "background_wake_tests.rs"]
mod tests;
