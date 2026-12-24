//! Changing one chat's model and effort for the PPM Assistant and a manager chat (`session_set_model`).
//!
//! It is the footer chip's own change (`set_model` / `set_effort` on the chat socket), made by another chat: the picks
//! are kept for the chat, an open chat follows through `Chats::apply_picks` (a Claude CLI kept between turns is
//! released, tabs are sent the new `session_state`), and every later turn runs on them. Nobody is asked first, up or
//! down, as for `org_member_update`; the user is told afterwards on a note card that names the caller and shows each
//! value as it was and as it is. Undo is the same tool called with the old values (or the chip), so nothing else records it.
//!
//! A running turn finishes on the old picks; an idle chat's next message starts on the new ones.

use rusqlite::Connection;
use serde_json::{json, Value};

use super::session_picks::{self, Pick};
use crate::org::{OrgChange, OrgChangeKind, OrgFieldChange};
use crate::{api, Server};

/// How long the `reason` shown on the note may be.
pub(crate) const REASON_MAX: usize = 300;

/// A chat's model and effort as it runs them: its own picks, else its provider's setting.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Picks {
    pub(crate) model: Option<String>,
    pub(crate) effort: Option<String>,
}

/// `resolveSessionModel` / `resolveSessionEffort`: the chat's own pick first, then the provider's setting.
pub(crate) fn current(db: &Connection, ai: &Value, session: &str, provider: &str) -> rusqlite::Result<Picks> {
    let (model, effort) = session_picks::stored(db, session)?;
    let setting = |key: &str| ai["providers"][provider][key].as_str().filter(|v| !v.is_empty()).map(str::to_owned);
    Ok(Picks { model: model.or_else(|| setting("model")), effort: effort.or_else(|| setting("effort")) })
}

/// A model id without the `[1m]` suffix the context-size choice adds.
fn bare(model: &str) -> &str {
    super::claude_spawn::strip_1m(model)
}

/// Whether a Claude chat's provider offers `model`: the list the chat footer and Settings offer (`claude_models::ids`), the
/// built-in table and every model a Claude CLI on this machine reported in its `init`.
pub(crate) fn claude_offers(home: &std::path::Path, model: &str) -> bool {
    let model = bare(model);
    !model.is_empty() && super::claude_models::ids(home).iter().any(|m| m == model)
}

/// Whether Codex's model list holds `model`. The rows are the picker's (`codex_catalog::model_rows`): `value` is the id
/// a turn is sent with, `label` the name shown.
pub(crate) fn codex_offers(rows: &[Value], model: &str) -> bool {
    rows.iter().any(|r| r["value"] == model)
}

/// Why this provider's chat cannot take `model`, or None when it can. The model must be one the chat's own provider
/// offers: a chat never changes provider here.
pub(crate) async fn check_model(s: &Server, provider: &str, project: &str, model: &str) -> Result<(), String> {
    match provider {
        "claude" => {
            if claude_offers(&s.home, model) {
                Ok(())
            } else {
                Err(format!(
                    "\"{model}\" is not a Claude model this chat can use. A chat keeps its provider; start a new chat to use another one. Claude models: {}.",
                    super::claude_models::ids(&s.home).join(", ")
                ))
            }
        }
        "codex" => {
            let (home, name) = (s.home.clone(), project.to_owned());
            let path = api::db(s.clone(), move |db| api::chat_project_path(db, &home, &name))
                .await
                .map_err(|e| e.1)?;
            let rows = super::codex_catalog::model_rows(s, path.as_ref()).await;
            if rows.is_empty() {
                return Err("Codex's model list could not be read just now, so the model was not changed. Try again in a moment.".into());
            }
            if codex_offers(&rows, model) {
                Ok(())
            } else {
                let names: Vec<&str> = rows.iter().filter_map(|r| r["value"].as_str()).collect();
                Err(format!(
                    "\"{model}\" is not a model Codex offers to this chat. A chat keeps its provider; start a new chat to use another one. Codex models: {}.",
                    names.join(", ")
                ))
            }
        }
        "antigravity" | "cursor" => Err(NO_PICKS.into()),
        _ => Err(NO_PICKS.into()),
    }
}

const NO_PICKS: &str = "PPM changes the model and effort of Claude and Codex chats only.";

/// Whether this provider's chats have a model and effort PPM can change. Names every provider, so a new one is a
/// decision here and never silently one of the two.
pub(crate) fn provider_has_picks(provider: &str) -> bool {
    match provider {
        "claude" | "codex" => true,
        "antigravity" | "cursor" => false,
        _ => false,
    }
}

/// The chat `session_set_model` works on.
#[derive(Clone, Debug)]
pub(crate) struct Subject {
    pub(crate) session_id: String,
    pub(crate) provider_id: String,
    pub(crate) title: String,
    pub(crate) project_name: String,
    /// The project's key (its path): where the note card is filed.
    pub(crate) project_key: String,
}

/// What was asked of the model and the effort.
#[derive(Clone, Debug)]
pub(crate) struct Want {
    pub(crate) model: Pick,
    pub(crate) effort: Pick,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Change {
    Unchanged { picks: Picks },
    /// `undo` is what to ask for to put the chat back exactly as it was: each pick it had of its own, else `default`.
    Changed { from: Picks, to: Picks, session_id: String, running: bool, undo: Picks },
}

/// What differs between a pick asked for and the chat's own stored pick: a pick equal to the provider's setting still
/// becomes the chat's own, and a chat with no pick of its own has nothing to clear.
fn differs(want: &Pick, stored: &Option<String>) -> bool {
    match want {
        Pick::Keep => false,
        Pick::Set(v) => stored.as_deref() != Some(v.as_str()),
        Pick::Clear => stored.is_some(),
    }
}

/// Applies `want` to the chat and returns what it ran on and what it runs on now. Only the picks that differ are sent on.
pub(crate) async fn change(s: &Server, subject: &Subject, want: Want) -> Result<Change, api::Failure> {
    let (session, provider) = (subject.session_id.clone(), subject.provider_id.clone());
    let (from, stored) = api::db(s.clone(), {
        let (session, provider) = (session.clone(), provider.clone());
        move |db| {
            let ai = super::prepare::config(db)?;
            Ok((current(db, &ai, &session, &provider)?, session_picks::stored(db, &session)?))
        }
    })
    .await?;
    let model = if differs(&want.model, &stored.0) { want.model } else { Pick::Keep };
    let effort = if differs(&want.effort, &stored.1) { want.effort } else { Pick::Keep };
    if model == Pick::Keep && effort == Pick::Keep {
        return Ok(Change::Unchanged { picks: from });
    }
    let applied = s.chats.apply_picks(s, &subject.session_id, &model, &effort).await?;
    let to = api::db(s.clone(), move |db| {
        let ai = super::prepare::config(db)?;
        Ok(current(db, &ai, &session, &provider)?)
    })
    .await?;
    let undo = Picks {
        model: Some(stored.0.unwrap_or_else(|| DEFAULT.into())),
        effort: Some(stored.1.unwrap_or_else(|| DEFAULT.into())),
    };
    Ok(Change::Changed { from, to, session_id: applied.session_id, running: applied.running, undo })
}

/// The word that clears a chat's own pick, so it runs on its provider's setting again.
pub(crate) const DEFAULT: &str = "default";

/// What the status read shows of a chat's picks: what it runs on now, which of them are its own, and when a change
/// applies (a running turn finishes on the model it started with).
pub(crate) fn view(db: &Connection, ai: &Value, session: &str, provider: &str, live: &Value) -> rusqlite::Result<Value> {
    let (own_model, own_effort) = session_picks::stored(db, session)?;
    let now = current(db, ai, session, provider)?;
    let running = live["phase"] != "idle";
    let running_model = if running { live["model"].clone() } else { Value::Null };
    // The `[1m]` context suffix is not another model: a turn on "claude-opus-5-6" runs the pick "claude-opus-5-6[1m]".
    let differs = match (running_model.as_str(), now.model.as_deref()) {
        (Some(running), Some(picked)) => bare(running) != bare(picked),
        (Some(_), None) => true,
        _ => false,
    };
    let applies = if differs { "next_turn" } else { "now" };
    Ok(json!({
        "model": now.model, "effort": now.effort,
        "modelIsChatsOwn": own_model.is_some(), "effortIsChatsOwn": own_effort.is_some(),
        "runningTurnModel": running_model, "appliesFrom": applies,
    }))
}

fn shown(v: &Option<String>) -> String {
    v.clone().unwrap_or_else(|| "the provider's default".into())
}

/// The note the user gets afterwards: who changed what, each value as it was and as it is.
pub(crate) fn note(subject: &Subject, by_chat: &str, from: &Picks, to: &Picks, reason: Option<&str>) -> OrgChange {
    let mut changes = Vec::new();
    if from.model != to.model {
        changes.push(OrgFieldChange { label: "Model", from: Some(shown(&from.model)), to: shown(&to.model) });
    }
    if from.effort != to.effort {
        changes.push(OrgFieldChange { label: "Effort", from: Some(shown(&from.effort)), to: shown(&to.effort) });
    }
    OrgChange {
        kind: OrgChangeKind::ChatPicksChanged,
        project_name: subject.project_name.clone(),
        project_key: subject.project_key.clone(),
        agent_session_id: subject.session_id.clone(),
        agent_provider_id: Some(subject.provider_id.clone()),
        agent_title: subject.title.clone(),
        by_chat: by_chat.to_owned(),
        changes,
        rules: None,
        warning: reason.filter(|r| !r.is_empty()).map(|r| format!("Why: {r}")),
    }
}

/// What the AI reads back about when the change applies.
pub(crate) fn takes_effect(running: bool) -> (&'static str, &'static str) {
    if running {
        ("next_turn", "The chat is running a turn: that turn finishes on the old model and effort, and its next turn starts on the new ones.")
    } else {
        ("now", "The chat is idle: its next message starts on the new model and effort (a Claude process kept for it was restarted).")
    }
}

/// `{ "model": …, "effort": … }` as the tool answers it.
pub(crate) fn picks_json(p: &Picks) -> Value {
    json!({"model": p.model, "effort": p.effort})
}

#[cfg(test)]
mod tests {
    use super::*;

    fn subject() -> Subject {
        Subject {
            session_id: "c1".into(),
            provider_id: "claude".into(),
            title: "Worker".into(),
            project_name: "demo".into(),
            project_key: "/p/demo".into(),
        }
    }
    fn picks(m: &str, e: &str) -> Picks {
        Picks { model: Some(m.into()), effort: Some(e.into()) }
    }

    #[test]
    fn a_claude_chat_takes_only_models_its_provider_offers() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path();
        assert!(claude_offers(home, "claude-sonnet-5-5"));
        assert!(claude_offers(home, "claude-opus-5-5[1m]"), "the context-size suffix is not a different model");
        assert!(!claude_offers(home, "gpt-6.1-sol"), "another provider's model is refused");
        assert!(!claude_offers(home, ""));
        // A model the Claude CLI on this machine reported is one the chat can take, as the footer and Settings offer it.
        assert!(!claude_offers(home, "claude-opus-5-7"));
        super::super::claude_models::remember(home, &json!([{"value": "claude-opus-5-7", "displayName": "Opus 5.7"}]));
        assert!(claude_offers(home, "claude-opus-5-7"));
        assert!(claude_offers(home, "claude-opus-5-7[1m]"));
    }

    #[test]
    fn a_codex_chat_takes_only_models_the_catalog_lists() {
        // The rows `codex_catalog::model_rows` answers: `value` and `label`, not the provider's raw `id`/`model`.
        let rows = vec![json!({"value": "gpt-6.1-sol", "label": "GPT-6.1-Sol", "isDefault": true}), json!({"value": "gpt-mini", "label": "Mini"})];
        assert!(codex_offers(&rows, "gpt-6.1-sol"));
        assert!(codex_offers(&rows, "gpt-mini"));
        assert!(!codex_offers(&rows, "GPT-6.1-Sol"), "the label is not an id a turn can be sent with");
        assert!(!codex_offers(&rows, "claude-sonnet-5-5"));
    }

    #[test]
    fn current_picks_are_the_chats_own_else_the_providers() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE chat_model_picks(id TEXT PRIMARY KEY,model TEXT,effort TEXT);
             CREATE TABLE chat_thinking_budgets(id TEXT PRIMARY KEY,budget INTEGER NOT NULL);",
        )
        .unwrap();
        let ai = json!({"providers": {"claude": {"model": "claude-opus-5-5", "effort": "high"}}});
        assert_eq!(current(&db, &ai, "c1", "claude").unwrap(), picks("claude-opus-5-5", "high"));
        session_picks::store_model(&db, "c1", "claude-sonnet-5-5").unwrap();
        assert_eq!(current(&db, &ai, "c1", "claude").unwrap(), picks("claude-sonnet-5-5", "high"), "only the model was picked");
        session_picks::store_effort(&db, "c1", "low").unwrap();
        assert_eq!(current(&db, &ai, "c1", "claude").unwrap(), picks("claude-sonnet-5-5", "low"));
        assert_eq!(current(&db, &ai, "codex-chat", "codex").unwrap(), Picks::default(), "no setting, no pick");
    }

    #[test]
    fn the_1m_suffix_is_not_a_model_change_for_the_running_turn() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE chat_model_picks(id TEXT PRIMARY KEY,model TEXT,effort TEXT);
             CREATE TABLE chat_thinking_budgets(id TEXT PRIMARY KEY,budget INTEGER NOT NULL);",
        )
        .unwrap();
        let ai = json!({"providers": {"claude": {"model": "claude-opus-5-6", "effort": "high"}}});
        session_picks::store_model(&db, "c1", "claude-opus-5-6[1m]").unwrap();
        let running = |model: &str| json!({"phase": "streaming", "model": model});
        assert_eq!(view(&db, &ai, "c1", "claude", &running("claude-opus-5-6")).unwrap()["appliesFrom"], "now");
        assert_eq!(view(&db, &ai, "c1", "claude", &running("claude-opus-5-6[1m]")).unwrap()["appliesFrom"], "now");
        assert_eq!(view(&db, &ai, "c1", "claude", &running("claude-opus-5-5")).unwrap()["appliesFrom"], "next_turn");
        assert_eq!(view(&db, &ai, "c1", "claude", &json!({"phase": "idle", "model": "claude-opus-5-5"})).unwrap()["appliesFrom"], "now");
    }

    #[test]
    fn the_note_names_the_caller_and_shows_each_changed_value_before_and_after() {
        let n = note(&subject(), "QL PPM", &picks("claude-opus-5-5", "high"), &picks("claude-sonnet-5-5", "high"), Some("Quiet manager"));
        assert_eq!(n.by_chat, "QL PPM");
        assert_eq!(n.changes.len(), 1, "an effort that did not move is not listed");
        assert_eq!(n.changes[0].label, "Model");
        assert_eq!(n.changes[0].from.as_deref(), Some("claude-opus-5-5"));
        assert_eq!(n.changes[0].to, "claude-sonnet-5-5");
        assert_eq!(n.warning.as_deref(), Some("Why: Quiet manager"));
        let both = note(&subject(), "PPM Assistant", &Picks::default(), &picks("claude-haiku-5-5", "low"), None);
        assert_eq!(both.changes.len(), 2);
        assert_eq!(both.changes[0].from.as_deref(), Some("the provider's default"));
        assert!(both.warning.is_none());
        let (title, body, payload) = crate::org::rules::change_cards::note_of(&both);
        assert_eq!(title, "PPM Assistant changed the model of \"Worker\"");
        assert!(body.contains("model chip"), "{body}");
        assert_eq!(payload["teamChange"]["heading"], "Chat model changed");
        assert_eq!(payload["teamChange"]["agentSessionId"], "c1");
    }

    #[test]
    fn a_running_chat_finishes_its_turn_on_the_old_picks() {
        assert_eq!(takes_effect(true).0, "next_turn");
        assert_eq!(takes_effect(false).0, "now");
    }
}
