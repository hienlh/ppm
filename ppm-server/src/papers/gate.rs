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
    // Matched and in force before anything slower (GitHub) is asked.
    let row = {
        let (paper, chats, call) = (paper.clone(), chats.clone(), call.clone());
        api::db(s.clone(), move |db| Ok(store::get(db, &paper)?.map(|p| (store::decide(&p, &chats, &call, now), p)))).await
    };
    let found = match row {
        Ok(Some((Ok(()), p))) => p,
        Ok(Some((Err(why), _))) => {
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
