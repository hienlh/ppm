//! Where a new AI-created Codex chat for ordinary work goes when the Codex reserve already holds ordinary work back:
//! to Claude, with a notice the creator and the user both see, or nowhere when no Claude account can take it either.
//! It never moves reserved work (images, video, scripts), and it never fires while any Codex account still has room
//! below its reserve line.
use super::{codex_accounts, codex_reserve::WorkClass, store};
use crate::{api, Server};

pub(crate) enum Route {
    /// Codex can take the work: nothing held back, or no managed Codex account to protect.
    Stay,
    /// Every usable Codex account is at its reserve line and Claude can take the work.
    Claude { reason: String },
    /// Every usable Codex account is at its reserve line and no Claude account can be picked.
    Refuse { reason: String },
}

/// Whether a Claude account can take a request right now. With no managed Claude accounts the chat would run on the
/// machine's own login, which this check cannot judge, so it counts as available.
async fn claude_can_take_work(s: &Server) -> bool {
    let managed = api::db(s.clone(), |db| Ok(!store::all(db, "claude")?.is_empty())).await.unwrap_or(false);
    if !managed {
        return true;
    }
    super::pick_account_for(s.clone(), "claude", None).await.is_ok_and(|picked| picked["id"].is_string())
}

/// The route for a new chat of ordinary work that asked for Codex.
pub(crate) async fn for_ordinary_work(s: &Server) -> Route {
    let rows = api::db(s.clone(), |db| store::all(db, "codex")).await.unwrap_or_default();
    let usable: Vec<&serde_json::Value> = rows
        .iter()
        .filter(|a| a["status"] == "active" && s.account_codex.refusal(a["id"].as_str().unwrap_or("")).is_none())
        .collect();
    if usable.is_empty() {
        return Route::Stay;
    }
    let blocked = codex_accounts::guard_blocked(s, &usable, WorkClass::Ordinary).await;
    let Some(reserve) = blocked.iter().find(|b| b.reserve) else { return Route::Stay };
    if blocked.len() < usable.len() {
        return Route::Stay;
    }
    if claude_can_take_work(s).await {
        Route::Claude { reason: reserve.message.clone() }
    } else {
        Route::Refuse { reason: format!("{} No Claude account can take it either, so the session was not created.", reserve.message) }
    }
}
