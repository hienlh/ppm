//! The PPM Assistant's paper tools (`ppm-assistant`):
//! - `paper_propose` (card, always asks, Full mode included): the user signs a paper on the card; only that press,
//!   from one of the user's own channels, writes it. A turn PPM opened on its own cannot propose (the broker refuses).
//!   The paper names the chat that may present it: this one, or a chat of a project (`chat`).
//! - `paper_use` (direct): presents a paper for the call that comes next in this turn. It runs nothing itself. Every
//!   chat has it on `ppm-sessions` too ([`call_session`]), with `blind_check_submit`.
//! - `paper_list` (direct): reads the book.
//! - `paper_revoke` (direct): revokes a paper; it only takes a power away.
//!
//! There is no tool that edits, moves or copies a paper.
use super::{gate, store};
use crate::assistant::approval_broker::{self as broker, Ask, Verdict};
use crate::assistant::settings_write::{not_approved, Answer, Refusal};
use crate::{api, Server};
use serde_json::{json, Value};

pub(crate) const PROPOSE: &str = "paper_propose";
pub(crate) const USE: &str = "paper_use";
pub(crate) const LIST: &str = "paper_list";
pub(crate) const REVOKE: &str = "paper_revoke";
pub(crate) const TOOLS: [&str; 4] = [PROPOSE, USE, LIST, REVOKE];

/// The definitions `tools/list` serves.
pub(crate) fn definitions() -> Vec<Value> {
    serde_json::from_str(include_str!("paper-tools.json")).expect("paper tool definitions")
}

pub(crate) async fn call(s: &Server, caller: &str, name: &str, args: &Value) -> Answer {
    match name {
        PROPOSE => propose(s, caller, args).await,
        USE => present(s, caller, args).await,
        LIST => list(s, args).await,
        REVOKE => revoke(s, caller, args).await,
        _ => Err(Refusal::Text(format!("Unknown paper tool: {}", name.chars().take(40).collect::<String>()))),
    }
}

fn text<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args[key].as_str().map(str::trim).filter(|s| !s.is_empty())
}

fn failed(e: crate::api::Failure) -> Refusal {
    Refusal::Text(format!("PPM could not read its paper book: {}", e.1))
}

/// An ISO 8601 time with its offset, or epoch milliseconds; None when absent.
pub(crate) fn parse_time(v: &Value, key: &str) -> Result<Option<i64>, String> {
    match v {
        Value::Null => Ok(None),
        Value::Number(n) => n.as_i64().filter(|ms| *ms > 1_000_000_000_000).map(Some).ok_or_else(|| format!("`{key}` must be epoch milliseconds or an ISO 8601 time.")),
        Value::String(s) => s
            .trim()
            .parse::<jiff::Timestamp>()
            .map(|t| Some(t.as_millisecond()))
            .map_err(|_| format!("`{key}` must be an ISO 8601 time with its offset, e.g. 2026-12-26T07:20:00Z.")),
        _ => Err(format!("`{key}` must be an ISO 8601 time.")),
    }
}

async fn propose(s: &Server, caller: &str, args: &Value) -> Answer {
    let now = crate::notifications::now_ms();
    // `call`, not `arguments`: a card reads `arguments` as Codex's wrapping of the whole input.
    let (t, summary) = super::propose::prepare(s, caller, args, now).await.map_err(|e| Refusal::Text(format!("{e} Nothing was signed.")))?;
    let ask = Ask {
        tool: PROPOSE,
        input: args.clone(),
        summary,
        connection_id: None,
        touches_private: false,
        always_ask: Some("a signed paper lets a later turn act without asking — asks even in Full mode".into()),
    };
    let (verdict, by) = broker::request_answered_by(s, crate::assistant::ASSISTANT_PROJECT, caller, ask).await;
    match verdict {
        Verdict::Approved { auto: false } => {}
        Verdict::Approved { auto: true } => return Err(Refusal::Text("Not signed: only the user's own press signs a paper. Nothing was signed.".into())),
        other => return Err(not_approved("Sign a paper", &other)),
    }
    let (caller, by) = (caller.to_owned(), by.unwrap_or_default());
    let signed = api::db(s.clone(), move |db| {
        let now = crate::notifications::now_ms();
        let p = store::NewPaper {
            target: &t.target, chat_id: &t.chat, valid_from: t.from.max(now), valid_until: t.until, uses: t.uses, reason: Some(&t.reason),
            proposed_by: &caller, signed_via: &by, request_id: None,
        };
        Ok(store::sign(db, &p, now)?.map(|paper| store::view(&paper, now)))
    })
    .await
    .map_err(failed)?;
    let mut view = signed.map_err(|e| Refusal::Text(format!("{e} Nothing was signed.")))?;
    view["outcome"] = json!("signed");
    view["note"] = json!("When the time comes, the chat named on the paper calls paper_use with this number in the turn that does the work, then makes exactly that call. Any other call asks as usual.");
    Ok(view)
}

/// The paper tools every chat has on `ppm-sessions`: `paper_use` and `blind_check_submit`, for chat `caller` (from its
/// token). An error is a text for the AI.
pub(crate) async fn call_session(s: &Server, caller: &str, name: &str, args: &Value) -> Result<Value, String> {
    match name {
        USE => present(s, caller, args).await.map_err(|e| match e {
            Refusal::Text(t) => t,
            Refusal::NotApproved(v) => v.to_string(),
        }),
        super::blind::SUBMIT_TOOL => {
            let v = super::blind::parse(args).map_err(|e| format!("{e} Nothing was recorded."))?;
            let (checker, now, rec) = (caller.to_owned(), crate::notifications::now_ms(), v.clone());
            let id = api::db(s.clone(), move |db| Ok(super::blind::record(db, &rec, &checker, now)?)).await.map_err(|e| e.1)?;
            Ok(super::blind::answer(&v, id))
        }
        _ => Err(format!("Unknown paper tool: {}", name.chars().take(40).collect::<String>())),
    }
}

/// The session tools [`call_session`] answers.
pub(crate) const SESSION_TOOLS: [&str; 2] = [USE, super::blind::SUBMIT_TOOL];

async fn present(s: &Server, caller: &str, args: &Value) -> Answer {
    let Some(id) = text(args, "paper").and_then(store::normalize_id) else {
        return Err(Refusal::Text("`paper` must be a paper number such as P-7F3K2M9QXA. Nothing is held.".into()));
    };
    let chats = gate::chat_ids(s, caller);
    let note = text(args, "reason").map(str::to_owned);
    let now = crate::notifications::now_ms();
    let (id2, chats2) = (id.clone(), chats.clone());
    let checked = api::db(s.clone(), move |db| {
        let Some(p) = store::get(db, &id2)? else { return Ok(Err("no paper has that number".to_owned())) };
        let verdict = store::presentable(&p, &chats2, now);
        let event = if verdict.is_ok() { "presented" } else { "refused" };
        let why = verdict.as_ref().err().cloned().or(note);
        store::record(db, &id2, &chats2[0], event, None, why.as_deref(), now)?;
        Ok(verdict.map(|()| p))
    })
    .await
    .map_err(failed)?;
    let p = checked.map_err(|why| {
        Refusal::Text(format!(
            "Paper {id} cannot be used: {why}. Nothing is held: ask the user as usual (in a turn PPM opened on its own, tell the user what you would have done)."
        ))
    })?;
    s.paper_holds.hold(caller, &id, now);
    Ok(json!({
        "outcome": "held", "paper": id, "allows": p.label, "usesLeft": p.uses_left, "validUntil": store::iso(p.valid_until),
        "note": "Make that exact call now, in this turn: PPM spends one use where it would have asked. Any other call asks as usual, and the paper is let go when this turn ends.",
    }))
}

async fn list(s: &Server, args: &Value) -> Answer {
    let all = args["all"] == true;
    let one = text(args, "paper").and_then(store::normalize_id);
    let now = crate::notifications::now_ms();
    api::db(s.clone(), move |db| {
        if let Some(id) = one {
            let Some(p) = store::get(db, &id)? else { return Ok(Err(format!("No paper has the number {id}."))) };
            let mut v = store::view(&p, now);
            v["book"] = json!(store::uses(db, &id, 20)?);
            return Ok(Ok(v));
        }
        Ok(Ok(json!({"papers": store::list(db, all, now)?})))
    })
    .await
    .map_err(failed)?
    .map_err(Refusal::Text)
}

async fn revoke(s: &Server, caller: &str, args: &Value) -> Answer {
    let Some(id) = text(args, "paper").and_then(store::normalize_id) else {
        return Err(Refusal::Text("`paper` must be a paper number such as P-7F3K2M9QXA.".into()));
    };
    let by = format!("assistant:{caller}");
    let now = crate::notifications::now_ms();
    let id2 = id.clone();
    let done = api::db(s.clone(), move |db| {
        let revoked = store::revoke(db, &id2, &by, now)?;
        Ok((revoked, store::get(db, &id2)?.map(|p| store::view(&p, now))))
    })
    .await
    .map_err(failed)?;
    match done {
        (true, Some(mut v)) => {
            v["outcome"] = json!("revoked");
            Ok(v)
        }
        (_, Some(v)) => Err(Refusal::Text(format!("Paper {id} was not active ({}), so nothing changed.", v["state"].as_str().unwrap_or("unknown")))),
        (_, None) => Err(Refusal::Text(format!("No paper has the number {id}."))),
    }
}

#[cfg(test)]
#[path = "tools_tests.rs"]
mod tests;
