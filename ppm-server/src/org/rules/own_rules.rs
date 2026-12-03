//! The rules a new agent starts with (`collab-org-hooks.ts:saveOwnRules` and `saveRoleRules`):
//! written as the agent's own layer by the AI that made it. In force at once and recorded in the
//! layer's history as an AI's change; or, when the user asked to approve every rule change an AI
//! makes (`rule_changes_need_approval`, on by default), waiting on a card with nothing in force.
use super::*;
use crate::assistant::card_store;

pub(crate) const NEW_AGENT_RULES_NOTE: &str = "The rules a new agent starts with.";

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum OwnRules {
    /// In force from the agent's first turn.
    Saved,
    /// Waiting for the user's approval on a card; nothing in force.
    Held,
}

/// Saves `text` as `child`'s own rules. `actor` is `manager`, `agent` or `assistant`. An `Err` is
/// the reason the rules were not saved, for the AI to tell the user; the agent itself exists.
pub(crate) async fn save_own_rules(
    s: &Server,
    child: &str,
    text: &str,
    actor: &'static str,
) -> Result<OwnRules, String> {
    let child = child.to_owned();
    let text = text.to_owned();
    let stored = api::db(s.clone(), move |db| {
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        if let Err(Failure(status, message)) = write::check_limits(&tx, "self", &child, &text, "") {
            if status.is_client_error() {
                return Ok(Err(message));
            }
            return Err(Failure(status, message));
        }
        let wait = crate::assistant::settings::ai_rule_changes_wait_for_approval(&tx);
        let now = jiff::Timestamp::now().as_millisecond();
        let cur = propose::read_stored(&tx, "self", &child)?.unwrap_or_default();
        if !wait {
            // The agent's own starting rules, read as its rules (not as unreviewed additions).
            let next = guard::StoredRules {
                approved: Some(text.clone()),
                accepted: Some(text.clone()),
                proposed: None,
                pending_hash: None,
                approved_at: None,
            };
            propose::write_layer_tx(&tx, "self", &child, &next, "ai_added", actor, &text, now)?;
            tx.commit()?;
            return Ok(Ok((OwnRules::Saved, None)));
        }
        // Nothing in force until the user approves the card; approving makes them the agent's rules.
        let hash = propose::proposal_hash("self", &child, "", &text);
        let next = guard::StoredRules {
            proposed: Some(text.clone()),
            pending_hash: Some(hash.clone()),
            ..cur
        };
        propose::write_layer_tx(&tx, "self", &child, &next, "ai_proposed", actor, &text, now)?;
        let exists: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM assistant_cards
              WHERE status='open' AND kind='rules_change' AND json_extract(payload_json,'$.rulesHash')=?)",
            [&hash],
            |r| r.get(0),
        )?;
        let card = if exists {
            None
        } else {
            let project_key: Option<String> = tx
                .query_row(
                    "SELECT project_key FROM org_members WHERE session_id=?",
                    [&child],
                    |r| r.get(0),
                )
                .optional()?;
            let project_name = match &project_key {
                Some(key) => Some(crate::org::project_name_for_key(&tx, key)?),
                None => None,
            };
            let label = layer::label(&tx, "self", &child)?;
            let diff_lines = diff::held_change_lines("", &text);
            let mut payload = guard::held_change_payload(diff_lines.as_deref());
            if let Some(obj) = payload.as_object_mut() {
                obj.insert("rulesHash".into(), json!(hash));
                obj.insert("rulesReason".into(), json!("approval_required"));
                obj.insert("rulesScope".into(), json!({"kind": "self", "id": child}));
                if let Some(name) = &project_name {
                    obj.insert("projectName".into(), json!(name));
                }
            }
            let title = format!(
                "{} proposed a change to its rules ({})",
                propose::by_words(actor),
                guard::clean_card_body(&label, 80)
            );
            let body = propose::with_note(
                &propose::held_text_for_actor("approval_required", None, actor),
                Some(NEW_AGENT_RULES_NOTE),
            );
            guard::insert_card_in(
                &tx,
                "rules_change",
                "open",
                project_key.as_deref(),
                None,
                &title,
                &body,
                &payload,
                now,
            )?
        };
        tx.commit()?;
        Ok(Ok((OwnRules::Held, card)))
    })
    .await
    .map_err(|e| e.1)??;
    let (state, card) = stored;
    if let Some(card) = card {
        card_store::announce(s, &card, true, "created").await;
    }
    if state == OwnRules::Held {
        review::sweep_stale_rules_cards(s).await;
    }
    Ok(state)
}
