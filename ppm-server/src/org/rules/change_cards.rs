//! The note an AI's change to the team leaves (`org-change-events.ts` + `org-change-cards.ts`): an
//! agent created (`create_session` with a `role`) or changed (`org_member_update`) without asking,
//! told after the fact. It is a `rules_note` card (a note, never waiting on the user) carrying
//! `payload.teamChange`, which the card views show as "Team changed" with each field as it was and
//! as it is, and which opens the agent's chat.
use super::*;
use crate::assistant::card_store;

const MAX_LINE: usize = 200;
const MAX_RULE_LINES: usize = 40;

/// One field as it was and as it is; `from` is `None` for a new agent.
pub(crate) struct OrgFieldChange {
    pub label: &'static str,
    pub from: Option<String>,
    pub to: String,
}

pub(crate) enum OrgChangeKind {
    AgentCreated,
    AgentChanged,
    /// An existing chat given a lasting role (`org_member_add`).
    AgentPromoted,
    /// Any chat's model or effort changed by another chat (`session_set_model`); not about the team's chart.
    ChatPicksChanged,
}

pub(crate) struct OrgChange {
    pub kind: OrgChangeKind,
    pub project_name: String,
    pub project_key: String,
    /// The agent the change is about, so the card opens its chat.
    pub agent_session_id: String,
    pub agent_provider_id: Option<String>,
    pub agent_title: String,
    /// The chat that made the change, in words ("QL PPM", "PPM Assistant").
    pub by_chat: String,
    pub changes: Vec<OrgFieldChange>,
    /// A new agent's first rules, in full.
    pub rules: Option<String>,
    /// Said plainly on the card, e.g. that the new agent runs every tool without asking.
    pub warning: Option<String>,
}

/// The title, body and payload of the note; pure, so it can be tested without a server.
pub(crate) fn note_of(e: &OrgChange) -> (String, String, Value) {
    use guard::clean_card_body;
    let who = clean_card_body(&e.by_chat, 80);
    let agent = clean_card_body(&e.agent_title, 80);
    let (title, undo) = match e.kind {
        OrgChangeKind::AgentCreated => (
            format!("{who} created the agent \"{agent}\""),
            "Done without asking you. To undo it, archive the agent on the chart.",
        ),
        OrgChangeKind::AgentChanged => (
            format!("{who} changed the agent \"{agent}\""),
            "Done without asking you. To undo it, change it back on the chart.",
        ),
        OrgChangeKind::AgentPromoted => (
            format!("{who} made a chat the agent \"{agent}\""),
            "Done without asking you. To undo it, remove the role on the chart; the chat stays as it is.",
        ),
        OrgChangeKind::ChatPicksChanged => (
            format!("{who} changed the model of \"{agent}\""),
            "Done without asking you. To put it back, pick the old values in the chat's model chip, or ask the same tool again with them.",
        ),
    };
    let body = match &e.warning {
        Some(w) => format!("{undo} {}", clean_card_body(w, 300)),
        None => undo.to_owned(),
    };
    let facts: Vec<Value> = e
        .changes
        .iter()
        .map(|c| {
            json!({
                "label": clean_card_body(c.label, 40),
                "from": c.from.as_deref().map(|f| clean_card_body(f, MAX_LINE)),
                "to": clean_card_body(&c.to, MAX_LINE),
            })
        })
        .collect();
    let mut payload = json!({
        "projectName": e.project_name,
        "teamChange": {
            "project": e.project_name,
            "agentSessionId": e.agent_session_id,
            "agentTitle": agent,
            "providerId": e.agent_provider_id,
            "facts": facts,
        },
    });
    if matches!(e.kind, OrgChangeKind::ChatPicksChanged) {
        payload["teamChange"]["heading"] = json!("Chat model changed");
    }
    let rules: Vec<String> = e
        .rules
        .as_deref()
        .unwrap_or("")
        .replace("\r\n", "\n")
        .split('\n')
        .filter(|l| !propose::es_trim(l).is_empty())
        .take(MAX_RULE_LINES)
        .map(|l| clean_card_body(l, MAX_LINE))
        .collect();
    if !rules.is_empty() {
        payload["added"] = json!(rules);
    }
    (title, body, payload)
}

/// Writes the note and tells every screen and the Telegram relay. A failure is logged, never
/// raised: the change is already made, and the note is only the telling.
pub(crate) async fn announce_org_change(s: &Server, e: OrgChange) {
    let (title, body, payload) = note_of(&e);
    let key = e.project_key.clone();
    let session = e.agent_session_id.clone();
    let card = api::db(s.clone(), move |db| {
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let now = jiff::Timestamp::now().as_millisecond();
        let card = guard::insert_card_in(
            &tx,
            "rules_note",
            "info",
            Some(&key),
            Some(&session),
            &title,
            &body,
            &payload,
            now,
        )?;
        tx.commit()?;
        Ok(card)
    })
    .await;
    match card {
        Ok(Some(card)) => card_store::announce(s, &card, false, "created").await,
        Ok(None) => {}
        Err(e) => log_warn!("org", "could not write the team-change note: {}", e.1),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn created() -> OrgChange {
        OrgChange {
            kind: OrgChangeKind::AgentCreated,
            project_name: "alpha".into(),
            project_key: "/p/alpha".into(),
            agent_session_id: "s-1".into(),
            agent_provider_id: Some("claude".into()),
            agent_title: "Mail manager".into(),
            by_chat: "PPM Assistant".into(),
            changes: vec![
                OrgFieldChange { label: "Title", from: None, to: "Mail manager".into() },
                OrgFieldChange { label: "Reports to", from: Some("Boss".into()), to: "Lead".into() },
            ],
            rules: Some("- one\r\n\r\n- two\n".into()),
            warning: Some("This agent runs every tool without asking.".into()),
        }
    }

    #[test]
    fn a_created_agent_says_who_made_it_how_to_undo_it_and_its_first_rules() {
        let (title, body, payload) = note_of(&created());
        assert_eq!(title, "PPM Assistant created the agent \"Mail manager\"");
        assert_eq!(
            body,
            "Done without asking you. To undo it, archive the agent on the chart. This agent runs every tool without asking."
        );
        assert_eq!(payload["projectName"], "alpha");
        assert_eq!(payload["teamChange"]["facts"][0]["from"], Value::Null);
        assert_eq!(payload["teamChange"]["facts"][1]["from"], "Boss");
        assert_eq!(payload["added"], json!(["- one", "- two"]));
    }

    #[test]
    fn a_changed_agent_says_to_change_it_back_and_carries_no_rules() {
        let mut e = created();
        e.kind = OrgChangeKind::AgentChanged;
        e.rules = None;
        e.warning = None;
        let (title, body, payload) = note_of(&e);
        assert_eq!(title, "PPM Assistant changed the agent \"Mail manager\"");
        assert_eq!(body, "Done without asking you. To undo it, change it back on the chart.");
        assert!(payload.get("added").is_none());
    }

    #[test]
    fn a_promoted_chat_says_who_made_it_an_agent_and_how_to_undo_it() {
        let mut e = created();
        e.kind = OrgChangeKind::AgentPromoted;
        e.warning = None;
        let (title, body, payload) = note_of(&e);
        assert_eq!(title, "PPM Assistant made a chat the agent \"Mail manager\"");
        assert_eq!(body, "Done without asking you. To undo it, remove the role on the chart; the chat stays as it is.");
        assert_eq!(payload["added"], json!(["- one", "- two"]));
    }

    #[test]
    fn text_from_an_ai_is_cleaned_and_capped_in_utf16_units() {
        let mut e = created();
        e.by_chat = "x".repeat(200);
        e.rules = Some(format!("- {}\n", "é".repeat(300)));
        let (title, _, payload) = note_of(&e);
        assert!(title.starts_with(&format!("{}…", "x".repeat(79))));
        let line = payload["added"][0].as_str().unwrap();
        assert_eq!(line.encode_utf16().count(), MAX_LINE);
        assert!(line.ends_with('…'));
    }

    #[test]
    fn lines_of_only_js_white_space_are_dropped_before_the_cap() {
        // A BOM is white space to JS `trim`: forty of them must not use up the forty slots.
        let mut e = created();
        e.rules = Some(format!("Keep\n{}\nLast", vec!["\u{FEFF}"; 40].join("\n")));
        let (_, _, payload) = note_of(&e);
        assert_eq!(payload["added"], json!(["Keep", "Last"]));
    }
}
