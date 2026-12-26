//! `message_assistant` (ppm-sessions, managers only): a project's manager chat writes to the PPM Assistant. The message
//! is queued (`ai_messages`) and starts an Assistant turn through the wake queue; no card is filed for the user.
//! Also the hand-off of a blocked card's `needs` (`hand_needs`), which takes the same road.
use super::{enqueue, store::NewMessage, Outcome};
use crate::{
    api::{self, Failure},
    assistant::report_tools::{manager_for_session, ManagerRow, NOT_A_MANAGER},
    mcp_http::text_result,
    Server,
};
use rusqlite::{Connection, OptionalExtension};
use serde_json::{json, Map, Value};

pub(crate) const TOOL: &str = "message_assistant";
pub(crate) const TEXT_MAX: usize = 4000;
const REF_MAX: usize = 100;

/// The checked arguments.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Args {
    pub text: String,
    pub about: Option<Map<String, Value>>,
    pub urgent: bool,
}

pub(crate) fn parse(raw: &Value) -> Result<Args, String> {
    let a = raw.as_object().ok_or("Arguments must be an object")?;
    if let Some(k) = a.keys().find(|k| !matches!(k.as_str(), "text" | "about" | "urgent")) {
        return Err(format!("Unknown message_assistant field `{}`", k.chars().take(40).collect::<String>()));
    }
    let text = a.get("text").and_then(Value::as_str).map(str::trim).filter(|t| !t.is_empty()).ok_or("`text` is required")?;
    if text.encode_utf16().count() > TEXT_MAX {
        return Err(format!("`text` is longer than {TEXT_MAX} characters; say it shorter, or write the details to a file in your project and give its path"));
    }
    let urgent = match a.get("urgent") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(_) => return Err("`urgent` must be true or false".into()),
    };
    let about = match a.get("about") {
        None | Some(Value::Null) => None,
        Some(Value::Object(o)) => {
            if o.is_empty() {
                None
            } else {
                for (k, v) in o {
                    if !matches!(k.as_str(), "card" | "task" | "chat") {
                        return Err("`about` takes only card, task and chat".into());
                    }
                    if !v.as_str().is_some_and(|s| !s.trim().is_empty() && s.chars().count() <= REF_MAX) {
                        return Err(format!("`about.{k}` must be a short id"));
                    }
                }
                Some(o.clone())
            }
        }
        Some(_) => return Err("`about` must be an object with card, task or chat".into()),
    };
    Ok(Args { text: text.to_owned(), about, urgent })
}

/// The project a chat id (or a Codex thread id) belongs to.
pub(crate) fn chat_project(db: &Connection, id: &str) -> rusqlite::Result<Option<String>> {
    db.query_row(
        "SELECT s.project FROM chat_sessions s LEFT JOIN codex_sessions c ON c.id=s.id WHERE s.id=?1 OR c.thread_id=?1 LIMIT 1",
        [id],
        |r| r.get::<_, Option<String>>(0),
    )
    .optional()
    .map(Option::flatten)
}

/// How the sender is named: its chat's title, else "Manager · <project>". One line, single spaces, no control or
/// zero-width-no-break character, at most 120 characters and no space at either end, with PPM's tags defused: what
/// `normalizeFromSessionTitle` in `src/shared/chat-from-session.ts` leaves unchanged, so the web rebuilds the
/// from-session header exactly.
pub(crate) fn sender_title(db: &Connection, caller: &ManagerRow) -> String {
    let title: Option<String> = db
        .query_row("SELECT title FROM session_titles WHERE session_id=?1", [&caller.session_id], |r| r.get(0))
        .optional()
        .ok()
        .flatten();
    let clean = |t: &str| -> String {
        let spaced: String = t.chars().map(|c| if c.is_control() || c == '\u{feff}' || c == '\u{2028}' || c == '\u{2029}' { ' ' } else { c }).collect();
        let flat = spaced.split_whitespace().collect::<Vec<_>>().join(" ");
        crate::schedules::neutralize_ppm_tags(flat.chars().take(120).collect::<String>().trim())
    };
    title
        .map(|t| clean(&t))
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| clean(&format!("Manager · {}", caller.project_name)))
}

fn message(db: &Connection, caller: &ManagerRow, text: &str, about: Option<Value>, urgent: bool, via: &'static str) -> NewMessage {
    NewMessage {
        from_session: caller.session_id.clone(),
        from_project: crate::schedules::neutralize_ppm_tags(&caller.project_name),
        from_title: sender_title(db, caller),
        from_kind: "manager",
        to_kind: "assistant",
        to_project: None,
        to_session: None,
        text: crate::schedules::neutralize_ppm_tags(text),
        about,
        urgent,
        via,
    }
}

/// When the Assistant will read it, as the sender is told.
fn wakes_hint(quiet: bool, urgent: bool, has_main: bool) -> &'static str {
    if !has_main {
        "when the PPM Assistant has a main chat again: it has none now, so the message waits"
    } else if urgent || !quiet {
        "soon: the Assistant reads it in its next turn PPM starts (at most 6 such turns an hour)"
    } else {
        "after the user's quiet hours end (mark it urgent only if it cannot wait)"
    }
}

pub(crate) async fn call(s: Server, session: String, raw: Value) -> Result<Value, Failure> {
    let args = match parse(&raw) {
        Ok(a) => a,
        Err(e) => return Ok(text_result(&e, true)),
    };
    let now = crate::assistant::startup::now_ms();
    let out = api::db(s.clone(), move |db| {
        let Some(caller) = manager_for_session(db, &session)? else {
            return Ok(Err(NOT_A_MANAGER.to_owned()));
        };
        if let Some(chat) = args.about.as_ref().and_then(|a| a.get("chat")).and_then(Value::as_str) {
            if chat_project(db, chat)?.as_deref() != Some(caller.project_name.as_str()) {
                return Ok(Err("`about.chat` must be a chat of your own project".to_owned()));
            }
        }
        let m = message(db, &caller, &args.text, args.about.map(Value::Object), args.urgent, "tool");
        let (outcome, paused_now) = enqueue(db, &m, now)?;
        // What the sender is told about when it is read, from the same connection (no database call on this thread).
        let settings = crate::assistant::settings::stored(db).unwrap_or(Value::Null);
        let quiet = crate::assistant::quiet_hours::in_quiet(now, &crate::assistant::quiet_hours::Quiet::from_settings(&settings), settings["timezone"].as_str());
        let has_main = crate::assistant::sessions::main_id(db).ok().flatten().is_some();
        let hint = wakes_hint(quiet, args.urgent, has_main);
        let held = super::pairs::held_card_after(db, &outcome, &m.from_session, super::pairs::ASSISTANT)?;
        Ok(Ok((outcome, paused_now.then(|| (m.from_session.clone(), m.from_title.clone())), hint, held)))
    })
    .await?;
    let (outcome, paused, hint, held) = match out {
        Ok(o) => o,
        Err(e) => return Ok(text_result(&e, true)),
    };
    // A message held on a pause card: the card shows it now.
    super::pairs::announce_card(&s, held).await;
    if let Some((sid, title)) = paused {
        super::pairs::file_pause_card(&s, (&sid, &title), (super::pairs::ASSISTANT, "PPM Assistant")).await;
    }
    let mut body = outcome.to_json();
    match &outcome {
        Outcome::Queued(_) => {
            super::wake_source::schedule(&s);
            body["wakes"] = json!(hint);
        }
        Outcome::Duplicate(_) => body["note"] = json!("The same message already went to the Assistant within the hour; nothing was sent again."),
        Outcome::Refused(_) => {}
    }
    plog!(Info, "ai-messages", "", "message_assistant {}", body["state"].as_str().unwrap_or("?"));
    Ok(text_result(&body.to_string(), matches!(outcome, Outcome::Refused(_))))
}

/// A blocked card's `needs { from, ask }`: the ask goes to the Assistant about that card. `from` names who can act: the
/// Assistant itself, or another project (the Assistant then asks that project's manager). Answers the hand-off as the
/// card's `handedTo` payload records it, and whether it just paused the manager–Assistant pair.
pub(crate) fn hand_needs(db: &mut Connection, caller: &ManagerRow, card_id: &str, from: &str, ask: &str, urgent: bool, now: i64) -> rusqlite::Result<(Value, bool)> {
    let for_project = (!from.eq_ignore_ascii_case("assistant")).then(|| from.to_owned());
    let mut about = json!({"card": card_id});
    if let Some(p) = &for_project {
        about["forProject"] = json!(p);
    }
    let text = match &for_project {
        Some(p) => format!("Blocked on a card: this needs project \"{p}\" (its manager chat). {ask}"),
        None => format!("Blocked on a card: this needs you. {ask}"),
    };
    let m = message(db, caller, &text, Some(about), urgent, "blocked_card");
    let (outcome, paused_now) = enqueue(db, &m, now)?;
    let mut handed = json!({"kind": "assistant", "via": "assistant"});
    if let Some(p) = for_project {
        handed["project"] = json!(p);
    }
    match outcome {
        Outcome::Queued(id) | Outcome::Duplicate(id) => {
            handed["messageId"] = json!(id);
            handed["state"] = json!("handed");
        }
        Outcome::Refused(reason) => {
            handed["state"] = json!("not_handed");
            handed["reason"] = json!(reason);
        }
    }
    Ok((handed, paused_now))
}

/// `needs` as a card tool takes it: `{ from: "assistant" | "<project name>", ask }`. `own_project` may not be named.
pub(crate) fn parse_needs(raw: Option<&Value>) -> Result<Option<(String, String)>, String> {
    let Some(v) = raw.filter(|v| !v.is_null()) else { return Ok(None) };
    let o = v.as_object().ok_or("`needs` must be an object { from, ask }")?;
    if o.keys().any(|k| k != "from" && k != "ask") {
        return Err("`needs` takes only `from` and `ask`".into());
    }
    let from = o.get("from").and_then(Value::as_str).map(str::trim).filter(|f| !f.is_empty() && f.chars().count() <= 100)
        .ok_or("`needs.from` must be \"assistant\" or a project's name")?;
    let ask = o.get("ask").and_then(Value::as_str).map(str::trim).filter(|a| !a.is_empty())
        .ok_or("`needs.ask` is required: what that chat should do")?;
    if ask.encode_utf16().count() > 1000 {
        return Err("`needs.ask` is longer than 1000 characters".into());
    }
    Ok(Some((from.to_owned(), ask.to_owned())))
}

/// Whether `from` names the Assistant or a registered project other than the caller's.
pub(crate) fn needs_target_error(db: &Connection, caller: &ManagerRow, from: &str) -> rusqlite::Result<Option<String>> {
    if from.eq_ignore_ascii_case("assistant") {
        return Ok(None);
    }
    if from.eq_ignore_ascii_case(&caller.project_name) {
        return Ok(Some("`needs.from` names your own project; do the work in your project, or ask the user".into()));
    }
    let known: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM projects WHERE lower(name)=lower(?1))", [from], |r| r.get(0))?;
    Ok((!known).then(|| format!("`needs.from`: no project named \"{}\" is registered in PPM; use \"assistant\" if you do not know which", from.chars().take(60).collect::<String>())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_takes_text_about_and_urgent_only() {
        let a = parse(&json!({"text":" Need Nxsys to open chat d637 ","about":{"chat":"abc"},"urgent":true})).unwrap();
        assert_eq!(a.text, "Need Nxsys to open chat d637");
        assert!(a.urgent);
        assert_eq!(a.about.unwrap()["chat"], "abc");
        assert!(parse(&json!({"text":""})).is_err());
        assert!(parse(&json!({"text":"x","approve":true})).unwrap_err().contains("Unknown"));
        assert!(parse(&json!({"text":"x","urgent":"yes"})).is_err());
        assert!(parse(&json!({"text":"x","about":{"user":"me"}})).is_err());
        assert!(parse(&json!({"text":"x".repeat(TEXT_MAX + 1)})).is_err());
        assert_eq!(parse(&json!({"text":"x","about":{}})).unwrap().about, None);
    }

    #[test]
    fn needs_takes_from_and_ask() {
        assert_eq!(parse_needs(None).unwrap(), None);
        assert_eq!(parse_needs(Some(&json!({"from":"Nxsys","ask":"open chat"}))).unwrap(), Some(("Nxsys".into(), "open chat".into())));
        assert!(parse_needs(Some(&json!({"from":"Nxsys"}))).is_err());
        assert!(parse_needs(Some(&json!({"from":"","ask":"x"}))).is_err());
        assert!(parse_needs(Some(&json!({"from":"a","ask":"x","to":"b"}))).is_err());
        assert!(parse_needs(Some(&json!("assistant"))).is_err());
    }
}
