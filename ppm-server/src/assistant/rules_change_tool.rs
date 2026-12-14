//! `rules_change_decide`: the PPM Assistant puts Approve or Revert on a held rules change (a `rules_change` card) in front
//! of the user, and decides it only once the user approves that card. The approval card shows the whole change, the same
//! lines Approve on the card itself would put in force, and is shown even in Full mode: which rules a chat follows is the
//! user's decision alone. The decision then goes through the same functions a press on Telegram does, so it closes the
//! rules card and announces it like any other answer.
use super::approval_broker::{self as broker, Ask, Verdict};
use super::card_summary::fact;
use super::settings_write::{not_approved_with, Refusal};
use crate::{api, Server};
use serde_json::{json, Value};

pub(crate) const TOOL: &str = "rules_change_decide";
pub(crate) const ALWAYS_ASK: &str = "it decides which rules a chat follows, which only the user decides";
const NOT_WAITING: &str = "That rules change is no longer waiting: it was decided, replaced or edited. Check chats_attention again.";
const NOT_WHOLE: &str = "This change cannot be shown in full here, so it cannot be approved from here. Tell the user to open the card in PPM (Waiting on you) and decide it there; it can still be reverted from here.";
const BASE_CHANGED: &str = "The rules changed after this was proposed, so approving it would undo that change. It can only be reverted; have it proposed again.";

/// A rules change checked and ready to put to the user.
#[derive(Debug)]
pub(crate) struct Plan {
    pub card_id: String,
    pub hash: String,
    pub action: &'static str,
    pub project: Option<String>,
    /// The layer it changes when that is not the project's manager rules: (kind, id).
    pub scope: Option<(String, String)>,
    pub summary: Value,
}

fn action_of(args: &Value) -> Result<&'static str, String> {
    match args["decision"].as_str() {
        Some("approve") => Ok("approve"),
        Some("revert") => Ok("revert"),
        _ => Err("`decision` must be \"approve\" or \"revert\".".into()),
    }
}

/// What the change touches, in the user's words.
fn layer_label(card: &Value) -> String {
    let scope = &card["payload"]["rulesScope"];
    match scope["kind"].as_str() {
        None => "The manager's rules".into(),
        Some(kind) => match super::held_file::by_scope(kind) {
            Some(held) => {
                let mut noun = held.noun.to_owned();
                if let Some(first) = noun.get_mut(0..1) {
                    first.make_ascii_uppercase();
                }
                noun
            }
            None => format!("Org rules ({kind})"),
        },
    }
}

/// The change as lines `+ added` / `- removed`, or the whole proposed text; None when the review has neither.
fn change_text(change: &Value) -> Option<String> {
    if let Some(lines) = change["changes"].as_array().filter(|l| !l.is_empty()) {
        let text = lines
            .iter()
            .map(|c| {
                let sign = match c["op"].as_str() {
                    Some("add") => "+",
                    Some("remove") => "-",
                    _ => " ",
                };
                format!("{sign} {}", c["line"].as_str().unwrap_or(""))
            })
            .collect::<Vec<_>>()
            .join("\n");
        return Some(text);
    }
    change["proposed"].as_str().filter(|p| !p.trim().is_empty()).map(str::to_owned)
}

/// Checks the call against the card PPM found and the change read live from its layer (`review_rules_change`), and
/// builds what the approval card shows. Never built from the agent's wording.
pub(crate) fn prepare(args: &Value, found: &[Value], change: Option<&Value>) -> Result<Plan, String> {
    let action = action_of(args)?;
    let card = match found {
        [one] => one,
        [] => return Err("No card with that id.".into()),
        _ => return Err("Several cards start with those characters: give more of the id.".into()),
    };
    if card["kind"] != "rules_change" {
        return Err("That card is not a held rules change. For a chat's own card use chat_answer_approval; a manager's decision card is answered only by the user's press (card_offer).".into());
    }
    if card["status"] != "open" {
        return Err(NOT_WAITING.into());
    }
    let Some(hash) = card["payload"]["rulesHash"].as_str().filter(|h| !h.is_empty()) else {
        return Err("That card names no change PPM can decide. Tell the user to open it in PPM.".into());
    };
    let change = change.cloned().unwrap_or(Value::Null);
    if change["waiting"] != true {
        return Err(NOT_WAITING.into());
    }
    let shown = change_text(&change);
    if action == "approve" {
        if change["baseChanged"] == true {
            return Err(BASE_CHANGED.into());
        }
        if shown.is_none() {
            return Err(NOT_WHOLE.into());
        }
    }
    let project = card["projectName"]
        .as_str()
        .or_else(|| card["payload"]["projectName"].as_str())
        .filter(|p| !p.is_empty())
        .map(str::to_owned);
    let scope = card["payload"]["rulesScope"]
        .as_object()
        .and_then(|s| Some((s.get("kind")?.as_str()?.to_owned(), s.get("id")?.as_str()?.to_owned())));
    if scope.is_none() && project.is_none() {
        return Err("That card names no project or rules layer. Tell the user to open it in PPM.".into());
    }
    let layer = layer_label(card);
    let place = project.as_deref().map(|p| format!(" of \"{p}\"")).unwrap_or_default();
    let headline = if action == "approve" {
        format!("Approve a change to {}{place}", layer.to_lowercase())
    } else {
        format!("Revert a change to {}{place}: keep the rules in force", layer.to_lowercase())
    };
    let mut answer = json!({"label": "Your answer", "value": if action == "approve" { "Approve change" } else { "Revert" }});
    if action == "approve" {
        answer["tone"] = json!("warning");
    }
    let mut facts = vec![];
    if let Some(p) = &project {
        facts.push(fact("Project", p, None));
    }
    facts.push(fact("Rules", &layer, None));
    facts.push(fact("Card", card["title"].as_str().unwrap_or("Rules change waiting"), None));
    facts.push(answer);
    let mut summary = json!({"headline": headline, "facts": facts});
    if let Some(text) = shown {
        summary["body"] = json!({
            "label": if action == "approve" { "What goes in force" } else { "What is dropped" },
            "text": text,
            "format": "code",
        });
    }
    if action == "approve" {
        summary["warning"] = json!(if change["hiddenCharacters"] == true {
            "These rules apply as soon as you approve. The change holds hidden characters, shown escaped above."
        } else {
            "These rules apply as soon as you approve."
        });
    }
    Ok(Plan {
        card_id: card["id"].as_str().unwrap_or_default().to_owned(),
        hash: hash.to_owned(),
        action,
        project,
        scope,
        summary,
    })
}

/// The decision itself, through the functions a press on the Telegram card uses.
async fn decide(s: &Server, plan: &Plan) -> Result<(), String> {
    if let Some((kind, id)) = &plan.scope {
        if let Some(held) = super::held_file::by_scope(kind) {
            return held.decide(s, id, plan.action, &plan.hash).await;
        }
        return crate::org::decide_layer_from_telegram(s.clone(), kind, id, plan.action, &plan.hash).await;
    }
    crate::org::decide_manager_from_telegram(s.clone(), plan.project.as_deref().unwrap_or(""), plan.action, &plan.hash).await
}

/// Reads the card and its live change again; the plan for them, or why there is nothing to put to the user.
async fn plan_for(s: &Server, args: &Value) -> Result<Plan, String> {
    let reference = args["card"]
        .as_str()
        .map(str::trim)
        .filter(|r| r.len() >= 4)
        .ok_or("`card` is the card's id, or at least its first 4 characters.")?
        .to_lowercase();
    let (found, change) = api::db(s.clone(), move |db| {
        let found = super::card_store::list_with_id_prefix(db, &reference, 2)?;
        let change = match found.as_slice() {
            [one] if one["kind"] == "rules_change" => Some(crate::org::review_rules_change(db, one)?),
            _ => None,
        };
        Ok((found, change))
    })
    .await
    .map_err(|e| e.1)?;
    prepare(args, &found, change.as_ref())
}

pub(crate) async fn call(s: &Server, caller: &str, args: &Value) -> Result<Value, Refusal> {
    let plan = plan_for(s, args).await.map_err(Refusal::Text)?;
    let input = json!({"card": plan.card_id, "decision": plan.action});
    let verdict = broker::request(
        s,
        super::ASSISTANT_PROJECT,
        caller,
        Ask {
            tool: TOOL,
            input,
            summary: plan.summary.clone(),
            connection_id: None,
            touches_private: false,
            always_ask: Some(ALWAYS_ASK.into()),
        },
    )
    .await;
    if !matches!(verdict, Verdict::Approved { .. }) {
        log_info!("assistant-cards", "rules change {} not decided by the Assistant: {}", plan.card_id, verdict.outcome());
        return Err(not_approved_with(TOOL, &verdict, &json!({"card": plan.card_id, "decision": plan.action})));
    }
    // The user approved what the card showed: decide it only if that is still the change waiting.
    let now = plan_for(s, &json!({"card": plan.card_id, "decision": plan.action})).await;
    if !now.as_ref().is_ok_and(|p| p.hash == plan.hash && p.summary["body"] == plan.summary["body"]) {
        return Err(Refusal::Text(format!(
            "Not decided: the change moved while the user was answering ({}). Nothing was changed.",
            now.err().unwrap_or_else(|| "it is no longer the one shown".into())
        )));
    }
    decide(s, &plan).await.map_err(|e| Refusal::Text(format!("Not decided: {e}")))?;
    log_info!("assistant-cards", "rules change {} {}d by the user through the Assistant (session {caller})", plan.card_id, plan.action);
    Ok(json!({
        "decided": true,
        "card": plan.card_id,
        "decision": plan.action,
        "note": if plan.action == "approve" { "The change is in force." } else { "The rules in force were kept; the change was dropped." },
    }))
}

#[cfg(test)]
#[path = "rules_change_tool_tests.rs"]
mod tests;
