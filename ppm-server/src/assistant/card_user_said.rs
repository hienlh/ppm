//! What the user already said about a task, handed back to the manager each time it files a card about that task.
//!
//! A third of the times the user had to answer a card with a question, the manager had assumed something the user had
//! already told it otherwise ("em có Outlook của anh rồi mà", "anh đã làm ticket đó rồi"), or asked again about a
//! matter the user had settled. The user's words live on the cards they answered, so PPM reads them back — the typed
//! replies and the buttons pressed on cards about the same task in the last 14 days — and puts them in the manager's
//! tool answer, with a nudge to fix the card when it contradicts them. The card itself carries the latest few, folded,
//! so the user sees at once whether the manager kept track.
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::sync::LazyLock;

/// How far back the user's words are read.
pub const WINDOW_MS: i64 = 14 * 24 * 60 * 60_000;
/// The most quotes handed to the manager.
pub const MANAGER_MAX: usize = 5;
/// The most quotes the card itself shows.
pub const CARD_MAX: usize = 3;
/// A quote is cut to this many characters.
const QUOTE_MAX: usize = 240;
/// The key the filed card's payload carries them under (`userSaid`), and the internal report field that brings them
/// there: never a field a manager may send, since `field_error` refuses any it does not know.
pub const PAYLOAD_KEY: &str = "userSaid";

/// One thing the user said or chose on an earlier card.
#[derive(Debug, Clone, PartialEq)]
pub struct Said {
    pub at: i64,
    pub text: String,
    pub card_title: String,
    /// The words read as the user correcting the manager.
    pub correction: bool,
}

/// A reply that tells the manager it had something wrong or asked again about a settled matter.
static CORRECTS: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(concat!(
        r"(?i)\b(?:không phải|ko phải|k phải|sai rồi|nhầm|anh (?:đã )?nói rồi|đã nói|đã bảo|bảo rồi|rồi mà|chứ không|chứ ko",
        r"|đâu có|có đâu|đã ok|ok rồi|đã duyệt|trả lời rồi|làm rồi|tạo rồi|có rồi",
        r"|that's wrong|not what i|i (?:already )?said|already told|i told you|not right)\b",
    ))
    .unwrap()
});

pub fn is_correction(text: &str) -> bool {
    CORRECTS.is_match(text)
}

fn cut(text: &str) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= QUOTE_MAX {
        return flat;
    }
    format!("{}…", flat.chars().take(QUOTE_MAX - 1).collect::<String>())
}

/// What a press on an answered card set: the chosen labels, or OK.
fn press_text(answer: &Value) -> Option<String> {
    if let Some(label) = answer["choice"]["label"].as_str() {
        return Some(format!("Chose \"{label}\""));
    }
    if let Some(all) = answer["choices"].as_array() {
        let labels: Vec<&str> = all.iter().filter_map(|c| c["label"].as_str()).collect();
        if !labels.is_empty() {
            return Some(format!("Chose \"{}\"", labels.join("\", \"")));
        }
    }
    (answer["ok"] == true).then(|| "OK".to_owned())
}

/// The task id a report's `task` reference names in this project ("ppm/76", "#76"), or `None`.
pub fn task_id(db: &Connection, project_key: &str, reference: &str) -> rusqlite::Result<Option<String>> {
    let digits: String = reference.rsplit(['/', '#']).next().unwrap_or("").trim().chars().filter(char::is_ascii_digit).collect();
    let Ok(number) = digits.parse::<i64>() else { return Ok(None) };
    db.query_row(
        "SELECT id FROM tasks WHERE project_key=?1 AND number=?2 AND deleted_at IS NULL",
        params![project_key, number],
        |r| r.get::<_, String>(0),
    )
    .optional()
}

/// The user's typed replies and presses on cards about this task, newest first, at most `limit`.
pub fn lookup(db: &Connection, project_key: &str, task_id: &str, now: i64, limit: usize) -> rusqlite::Result<Vec<Said>> {
    let since = now - WINDOW_MS;
    let mut all: Vec<Said> = Vec::new();
    let mut typed = db.prepare(
        "SELECT r.reply, r.created_at, c.title FROM assistant_card_replies r JOIN assistant_cards c ON c.id=r.card_id
         WHERE c.project_key=?1 AND json_extract(c.payload_json,'$.aboutTask.taskId')=?2 AND r.created_at>=?3
           AND trim(r.reply)!='' ORDER BY r.created_at DESC LIMIT ?4",
    )?;
    for row in typed.query_map(params![project_key, task_id, since, limit as i64], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?))
    })? {
        let (reply, at, title) = row?;
        all.push(Said { at, correction: is_correction(&reply), text: cut(&reply), card_title: cut(&title) });
    }
    let mut pressed = db.prepare(
        "SELECT answer_json, coalesce(json_extract(answer_json,'$.at'), updated_at), title FROM assistant_cards
         WHERE project_key=?1 AND json_extract(payload_json,'$.aboutTask.taskId')=?2
           AND status IN ('answered','resolved') AND json_extract(answer_json,'$.by')='user'
           AND coalesce(json_extract(answer_json,'$.at'), updated_at)>=?3
         ORDER BY 2 DESC LIMIT ?4",
    )?;
    for row in pressed.query_map(params![project_key, task_id, since, limit as i64], |r| {
        Ok((r.get::<_, Option<String>>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?))
    })? {
        let (answer, at, title) = row?;
        let answer = answer.and_then(|a| serde_json::from_str::<Value>(&a).ok()).unwrap_or(Value::Null);
        if let Some(text) = press_text(&answer) {
            all.push(Said { at, correction: false, text, card_title: cut(&title) });
        }
    }
    all.sort_by(|a, b| b.at.cmp(&a.at));
    all.dedup_by(|a, b| a.text == b.text && a.card_title == b.card_title);
    all.truncate(limit);
    Ok(all)
}

fn age(now: i64, at: i64) -> String {
    let minutes = ((now - at).max(0)) / 60_000;
    match minutes {
        0..=59 => format!("{minutes} min ago"),
        60..=2879 => format!("{} h ago", minutes / 60),
        _ => format!("{} days ago", minutes / 1440),
    }
}

/// The lines added to the manager's tool answer. `None` when the user said nothing about the task in the window.
pub fn manager_note(said: &[Said], task_ref: &str, now: i64) -> Option<String> {
    if said.is_empty() {
        return None;
    }
    let lines: Vec<String> = said
        .iter()
        .map(|s| {
            let mark = if s.correction { " (a correction)" } else { "" };
            format!("- {} on \"{}\"{mark}: \"{}\"", age(now, s.at), s.card_title, s.text)
        })
        .collect();
    let mut note = format!(
        "What the user said on earlier cards about {task_ref} (newest first):\n{}\nIf this card assumes anything they told you otherwise, or asks again what they already settled, fix it now with `report_update`.",
        lines.join("\n")
    );
    if said.iter().any(|s| s.correction) {
        note.push_str(" One of these corrected you: if that fact is not in your memory yet, save it with memory_write so the next card does not repeat the mistake.");
    }
    Some(note)
}

/// What the filed card carries: the latest few, as `{at, text}`.
pub fn card_payload(said: &[Said]) -> Option<Value> {
    if said.is_empty() {
        return None;
    }
    Some(Value::Array(said.iter().take(CARD_MAX).map(|s| json!({"at": s.at, "text": s.text})).collect()))
}

#[cfg(test)]
#[path = "card_user_said_tests.rs"]
mod tests;
