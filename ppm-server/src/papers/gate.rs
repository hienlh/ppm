//! The one check every place that asks the user runs first: does the chat hold a paper (`paper_use`, this turn) that
//! stands for exactly this call? Then what must still hold is checked (`conditions`), one use is spent and the call runs
//! without a card, and without the refusal a turn PPM opened on its own gets. Otherwise nothing changes: the place asks,
//! or refuses, as it always did.
//!
//! Wired into: the PPM Assistant's broker (`approval_broker::request_with_paper`), a chat's shell tool calls (Claude's
//! PreToolUse permission hook, which decides before `can_use_tool` is ever asked, and Codex's command approvals, in
//! `chat/socket.rs`) and the session tools' cards (`collab/approvals.rs`).
use super::{
    conditions::{self, Pin},
    store, target,
};
use crate::{api, Server};
use serde_json::{json, Value};

/// A paper spent for one call.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Spent {
    pub paper: String,
    pub allows: String,
    pub uses_left: i64,
    pub chat: String,
    /// The command to run instead of the one asked for: a merge pinned to the commit PPM checked.
    pub updated_command: Option<String>,
}

/// The ids a chat goes by: the one its token or turn names, and the one it was renamed to (a Codex thread id).
pub(crate) fn chat_ids(s: &Server, chat: &str) -> Vec<String> {
    let mut ids = vec![chat.to_owned()];
    for other in [s.chats.assistant_canonical(chat), s.chats.canonical_of(chat)] {
        if !ids.contains(&other) {
            ids.push(other);
        }
    }
    ids
}

/// [`spend_for_call`] where the place that asks cannot change the call (the Assistant's broker, the session tools).
pub(crate) async fn spend_for(s: &Server, chat: &str, tool: &str, input: &Value) -> Option<Spent> {
    spend_for_call(s, chat, tool, input, Pin::None).await
}

/// Spends the paper `chat` holds when it stands for this call and what it needs still holds. None when the call is on
/// the spot, no paper may stand for it, the chat holds none, or the held one does not allow it now (that refusal goes in
/// the paper's book, and the held paper stays held for the call it does stand for).
pub(crate) async fn spend_for_call(s: &Server, chat: &str, tool: &str, input: &Value, pin: Pin) -> Option<Spent> {
    // Nearly always nobody holds a paper: then nothing below is worked out.
    if s.paper_holds.is_empty() {
        return None;
    }
    // The floor first, whatever any paper says.
    if target::on_the_spot(tool, input).is_some() {
        return None;
    }
    let call = target::of_call(tool, input)?;
    let chats = chat_ids(s, chat);
    let now = crate::notifications::now_ms();
    // Taken, so a second call made at once on the same presentation finds nothing; put back below when this call was
    // not the one the paper stands for.
    let (held_under, paper, presented_at) = s.paper_holds.take(&chats, now)?;
    let refuse = |why: String| {
        let (s, paper, chat, call) = (s.clone(), paper.clone(), held_under.clone(), call.locked.clone());
        async move {
            log_info!("papers", "paper={paper} not spent by chat={chat}: {why}");
            let _ = api::db(s.clone(), move |db| Ok(store::record(db, &paper, &chat, "refused", Some(&call), Some(why.as_str()), now)?)).await;
        }
    };
    // Matched and in force before anything slower (GitHub) is asked. A message also goes only while its chat runs in
    // the mode it ran in when the paper was signed.
    let states = (call.kind == "session_message").then(|| s.chats.chat_target_states()).unwrap_or_default();
    let row = {
        let (paper, chats, call) = (paper.clone(), chats.clone(), call.clone());
        api::db(s.clone(), move |db| {
            let Some(p) = store::get(db, &paper)? else { return Ok(None) };
            let decided = match as_the_paper_names(db, &p, &call)? {
                Ok(call) => {
                    let verdict = match store::decide(&p, &chats, &call, now) {
                        Ok(()) if call.kind == "session_message" => same_mode(db, &p, &call, &states)?,
                        other => other,
                    };
                    (verdict, call)
                }
                Err(why) => (Err(why), call),
            };
            Ok(Some((decided.0, p, decided.1)))
        })
        .await
    };
    let (found, call) = match row {
        Ok(Some((Ok(()), p, call))) => (p, call),
        Ok(Some((Err(why), _, _))) => {
            refuse(why).await;
            s.paper_holds.put_back(&held_under, &paper, presented_at);
            return None;
        }
        Ok(None) | Err(_) => {
            s.paper_holds.put_back(&held_under, &paper, presented_at);
            return None;
        }
    };
    let updated_command = match conditions::check(s, &found, call.locked["command"].as_str(), pin, &chats).await {
        Ok(updated) => updated,
        Err(why) => {
            refuse(why).await;
            s.paper_holds.put_back(&held_under, &paper, presented_at);
            return None;
        }
    };
    let spent = {
        let (paper, chats, call) = (paper.clone(), chats.clone(), call.clone());
        api::db(s.clone(), move |db| Ok(store::spend(db, &paper, &chats, &call, now)?)).await
    };
    match spent {
        Ok(Ok((uses_left, allows))) => {
            log_info!("papers", "paper={paper} spent by chat={held_under} for {} ({uses_left} left)", call.label);
            Some(Spent { paper, allows, uses_left, chat: held_under, updated_command })
        }
        Ok(Err(why)) => {
            log_info!("papers", "paper={paper} not spent by chat={held_under}: {why}");
            s.paper_holds.put_back(&held_under, &paper, presented_at);
            None
        }
        Err(e) => {
            log_warn!("papers", "paper={paper} could not be checked: {}", e.1);
            s.paper_holds.put_back(&held_under, &paper, presented_at);
            None
        }
    }
}

/// The chat row `id` names (the id PPM gave it, its Codex thread id or its Antigravity ACP id), or None when no chat or
/// more than one chat goes by it: an id that could name two chats names neither.
fn chat_row(db: &rusqlite::Connection, id: &str) -> rusqlite::Result<Option<String>> {
    let rows = chat_rows(db, id)?;
    Ok(if rows.len() == 1 { rows.into_iter().next() } else { None })
}

/// Up to two chat rows `id` names.
fn chat_rows(db: &rusqlite::Connection, id: &str) -> rusqlite::Result<Vec<String>> {
    let mut st = db.prepare_cached(
        "SELECT DISTINCT s.id FROM chat_sessions s
           LEFT JOIN codex_sessions c ON c.id=s.id
           LEFT JOIN antigravity_sessions a ON a.id=s.id
          WHERE s.id=?1 OR c.thread_id=?1 OR a.acp_id=?1 LIMIT 2",
    )?;
    let rows: Vec<String> = st.query_map([id], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
    Ok(rows)
}

/// What `chat_target_states` gives: each open chat's provider and live mode.
pub(crate) type ChatStates = std::collections::HashMap<String, crate::schedules::scheduler::ChatTargetState>;

/// The permission mode a message to chat `id` would run in now (`permission_mode::target_mode`, as the card of such a
/// message shows it), or None when `id` names no one chat.
pub(crate) fn message_target_mode(db: &rusqlite::Connection, chats: &ChatStates, id: &str) -> Result<Option<String>, api::Failure> {
    let Some(row) = chat_row(db, id)? else { return Ok(None) };
    let ai = crate::chat::prepare::config(db)?;
    let provider = crate::basic::sessions::row_provider(db, &row);
    Ok(Some(crate::chat::permission_mode::target_mode(db, &ai, chats, &row, provider).0))
}

/// Why a message paper does not stand for a call now because the target chat's mode moved since it was signed, or Ok.
/// A paper signed before modes were locked names none, and is not held to one.
fn same_mode(db: &rusqlite::Connection, p: &store::Paper, call: &target::Target, chats: &ChatStates) -> Result<Result<(), String>, api::Failure> {
    let Some(signed) = p.target["targetMode"].as_str() else { return Ok(Ok(())) };
    let to = call.locked["target"].as_str().unwrap_or("");
    let now = message_target_mode(db, chats, to)?;
    if now.as_deref() == Some(signed) {
        return Ok(Ok(()));
    }
    Ok(Err(format!(
        "the chat would now run the message in \"{}\", not in \"{signed}\" as when the paper was signed",
        now.as_deref().unwrap_or("an unknown mode")
    )))
}

/// Why a paper for a message refuses a call whose chat id names more than one chat.
const TWO_CHATS: &str = "the chat id names more than one chat, so the paper stands for neither";

/// The ids one chat goes by: the id PPM gave it, its Codex thread id and its Antigravity ACP id (when it has them).
/// Empty for an id that names no chat of a project, or more than one.
pub(crate) fn chat_aliases(db: &rusqlite::Connection, id: &str) -> rusqlite::Result<Vec<String>> {
    use rusqlite::OptionalExtension;
    let Some(row) = chat_row(db, id)? else { return Ok(Vec::new()) };
    let found = db
        .query_row(
            "SELECT s.id, c.thread_id, a.acp_id FROM chat_sessions s
               LEFT JOIN codex_sessions c ON c.id=s.id
               LEFT JOIN antigravity_sessions a ON a.id=s.id
              WHERE s.id=?1",
            [&row],
            |r| Ok([r.get::<_, Option<String>>(0)?, r.get::<_, Option<String>>(1)?, r.get::<_, Option<String>>(2)?]),
        )
        .optional()?;
    let mut out: Vec<String> = Vec::new();
    for alias in found.into_iter().flatten().flatten() {
        if !alias.is_empty() && !out.contains(&alias) {
            out.push(alias);
        }
    }
    Ok(out)
}

/// The call as the paper names it. A message goes to a chat that may go by more than one id (a Codex chat's thread id
/// and the id PPM gave it), and the user may have signed either: when both ids name the very same chat (and each names
/// only that one), the call is compared under the paper's id. Anything else is compared as it came. Err when the call's
/// chat id names more than one chat: then no paper stands for it, the same id signed included.
fn as_the_paper_names(db: &rusqlite::Connection, p: &store::Paper, call: &target::Target) -> rusqlite::Result<Result<target::Target, String>> {
    let (Some(signed), Some(asked)) = (p.target["target"].as_str(), call.locked["target"].as_str()) else { return Ok(Ok(call.clone())) };
    if call.kind != "session_message" {
        return Ok(Ok(call.clone()));
    }
    if chat_rows(db, asked)?.len() > 1 {
        return Ok(Err(TWO_CHATS.into()));
    }
    if signed == asked {
        return Ok(Ok(call.clone()));
    }
    let (signed_row, asked_row) = (chat_row(db, signed)?, chat_row(db, asked)?);
    if signed_row.is_none() || signed_row != asked_row {
        return Ok(Ok(call.clone()));
    }
    let mut same = call.clone();
    same.locked["target"] = json!(signed);
    Ok(Ok(same))
}

/// The tool name the session tools' cards ask under (`collab/approvals.rs`).
pub(crate) const SESSION_TOOL: &str = "ppm:session_collab";

/// Spends the paper `chat` holds for this session-tool card (a message to a chat) and tells the chat the call ran on
/// it, as a remembered rule's auto-approval does. The session tools' cards (`collab::approvals::request`) and the PPM
/// Assistant's message in a turn PPM opened on its own (`collab::send`) both go through it.
pub(crate) async fn spend_and_announce(s: &Server, project: &str, chat: &str, input: &Value) -> Option<Spent> {
    let spent = spend_for(s, chat, SESSION_TOOL, input).await?;
    let request = format!("paper-{}", uuid::Uuid::new_v4());
    s.chats.emit_auto_event(project, chat, auto_approved_event(&request, SESSION_TOOL, &spent));
    Some(spent)
}

/// The one of `ids` (the ids one chat goes by) under which that chat holds a paper now, or None.
pub(crate) fn holder(s: &Server, ids: &[&str]) -> Option<String> {
    if s.paper_holds.is_empty() {
        return None;
    }
    let now = crate::notifications::now_ms();
    ids.iter().find(|id| s.paper_holds.peek(&chat_ids(s, id), now).is_some()).map(|id| (*id).to_owned())
}

/// Whether `tool` is one a paper may ever name: a shell command, a message to a chat, a Settings action.
fn paper_tool(tool: &str) -> bool {
    let bare = target::bare_tool(tool);
    super::target_shell::is_shell_tool(bare) || bare == target::SESSION_COLLAB || bare == crate::assistant::settings_actions::RUN_TOOL
}

/// Writes in the book of the paper `chat` holds that PPM refused this call, and why: every guard that refuses a call a
/// paper could name calls it, so a held paper that was not used says what stopped it. Nothing when the chat holds no
/// paper. The line names only what a paper would lock (a message's chat and the sha256 of its text, never the text).
pub(crate) async fn note_refusal(s: &Server, chat: &str, tool: &str, input: &Value, why: &str) {
    if let Some(held) = held_for_refusal(s, chat, tool) {
        record_refusal(s, held, tool, input, why).await;
    }
}

/// The paper `chat` holds now, when a refusal of `tool` would go in its book: (the id it is held under, the paper).
/// Looked up at once, so a refusal written a moment later (from a spawned task) still finds the paper after the turn
/// ended and let it go.
pub(crate) fn held_for_refusal(s: &Server, chat: &str, tool: &str) -> Option<(String, String)> {
    if s.paper_holds.is_empty() || !paper_tool(tool) {
        return None;
    }
    s.paper_holds.peek(&chat_ids(s, chat), crate::notifications::now_ms())
}

/// Writes the `refused` line [`note_refusal`] describes for a paper found by [`held_for_refusal`].
pub(crate) async fn record_refusal(s: &Server, held: (String, String), tool: &str, input: &Value, why: &str) {
    let (held_under, paper) = held;
    let now = crate::notifications::now_ms();
    let call = target::of_call(tool, input).map(|t| t.locked).unwrap_or_else(|| json!({"tool": target::bare_tool(tool)}));
    let why: String = why.chars().take(300).collect();
    log_info!("papers", "paper={paper} held by chat={held_under}: a call was refused: {why}");
    let p = paper.clone();
    if let Err(e) = api::db(s.clone(), move |db| Ok(store::record(db, &p, &held_under, "refused", Some(&call), Some(&why), now)?)).await {
        log_warn!("papers", "paper={paper} refusal not recorded: {}", e.1);
    }
}

/// The chat event that says a call ran on a paper, as remembered rules say theirs (`auto_approved`).
pub(crate) fn auto_approved_event(request_id: &str, tool: &str, spent: &Spent) -> Value {
    json!({"type": "auto_approved", "requestId": request_id, "tool": tool, "source": "paper", "paper": spent.paper,
        "label": format!("Signed paper {}: {}", spent.paper, spent.allows)})
}

/// The tool input to run: the one asked for, with its command replaced when the paper pinned it.
pub(crate) fn updated_input(input: &Value, spent: &Spent) -> Value {
    let mut out = input.clone();
    if let Some(cmd) = &spent.updated_command {
        out["command"] = json!(cmd);
    }
    out
}

/// Writes how the call a paper stood for ended: `done`, or `failed` with why. The use stays spent either way, so a
/// paper never runs its call twice.
pub(crate) async fn finish(s: &Server, spent: &Spent, ok: bool, note: Option<String>) {
    let (paper, chat) = (spent.paper.clone(), spent.chat.clone());
    let event = if ok { "done" } else { "failed" };
    let now = crate::notifications::now_ms();
    if let Err(e) = api::db(s.clone(), move |db| Ok(store::record(db, &paper, &chat, event, None, note.as_deref(), now)?)).await {
        log_warn!("papers", "paper={} outcome not recorded: {}", spent.paper, e.1);
    }
}
