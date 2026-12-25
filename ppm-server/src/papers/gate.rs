//! The one check every place that asks the user runs first: does the chat hold a paper (`paper_use`, this turn) that
//! stands for exactly this call? Then one use is spent and the call runs without a card, and without the refusal a
//! turn PPM opened on its own gets. Otherwise nothing changes: the place asks, or refuses, as it always did.
//!
//! It is wired into the PPM Assistant's broker (`approval_broker::request_with_paper`), where `settings_run` asks before
//! spending a limit reset. A chat's own tool cards and the session tools do not consult it yet.
use super::{store, target};
use crate::{api, Server};
use serde_json::Value;

/// A paper spent for one call.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Spent {
    pub paper: String,
    pub allows: String,
    pub uses_left: i64,
    pub chat: String,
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

/// Spends the paper `chat` holds when it stands for this call. None when the call is on the spot, no paper may stand
/// for it, the chat holds none, or the held one does not allow it (that refusal goes in the paper's book).
pub(crate) async fn spend_for(s: &Server, chat: &str, tool: &str, input: &Value) -> Option<Spent> {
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
    let spent = {
        let (paper, chats, call) = (paper.clone(), chats.clone(), call.clone());
        api::db(s.clone(), move |db| Ok(store::spend(db, &paper, &chats, &call, now)?)).await
    };
    match spent {
        Ok(Ok((uses_left, allows))) => {
            log_info!("papers", "paper={paper} spent by chat={held_under} for {} ({uses_left} left)", call.label);
            Some(Spent { paper, allows, uses_left, chat: held_under })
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
