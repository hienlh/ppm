//! Agent layer reads and approval-only drafts. Never applies rules, including Full mode.
use crate::{api, org::rules::propose::{self, ProposeCaller, ProposeError}, Server};
use serde_json::Value;

pub(crate) const READ: &str = "agent_rules_get";
pub(crate) const PROPOSE: &str = "agent_rules_propose";

pub(crate) async fn read(s: &Server, args: &Value) -> Result<Value, String> {
    let agent = args["agent"].as_str().filter(|v| !v.is_empty()).ok_or("agent is required")?.to_owned();
    let scope = args["scope"].as_str().unwrap_or("self").to_owned();
    api::db(s.clone(), move |db| propose::agent_rules(db, &agent, &scope)).await.map_err(|e| e.1)
}

pub(crate) async fn read_visible(s: &Server, caller: &str, args: &Value) -> Result<Value, String> {
    let value = read(s, args).await?;
    let sid = caller.to_owned();
    let provenance = s.assistant_provenance.clone();
    api::db(s.clone(), move |db| {
        let canonical = super::hub_tools::resolve_migrated_in_db(db, &sid);
        let phone_turn = provenance.provenance(&canonical, None).started_by != super::provenance::StartedBy::UserPpm;
        if super::card_notes::entry::answers_reach_phone(db, &canonical, phone_turn)
            && super::telegram::card_relay::detail_in(db, &value) == super::telegram::card_format::Detail::Title {
            return Ok(Err("This project's rules are private on Telegram. Open its Rules screen in PPM.".into()));
        }
        Ok(Ok(value))
    }).await.map_err(|e| e.1)?
}

pub(crate) async fn propose(s: &Server, caller: &str, args: &Value) -> Result<Value, String> {
    if !matches!(args["scope"].as_str(), Some("self" | "reports")) {
        return Err("scope must be self or reports".into());
    }
    if args["baseHash"].as_str().is_none_or(str::is_empty) { return Err("Read agent_rules_get first: baseHash is required".into()); }
    let source = &args["sourceMessage"];
    for field in ["sessionId", "messageId"] {
        if source[field].as_str().is_none_or(|v| v.is_empty() || v.len() > 200) {
            return Err(format!("sourceMessage.{field} is required (at most 200 bytes)"));
        }
    }
    let out = Box::pin(propose::propose(s, ProposeCaller { session_id: caller.into(), is_assistant: true }, args.clone()))
        .await.map_err(|e| match e { ProposeError::Refusal(e) | ProposeError::Internal(e) => e })?;
    Ok(crate::collab::org_tools::propose_answer(out))
}
