//! `settings_set` and `settings_undo` on the Assistant's MCP endpoint. One card covers a whole call: Full mode skips it when
//! every change is `direct` (and the turn is the user's), any `card` setting makes it show. After Allow every value is read
//! again; if one moved while the card waited nothing is written (`stale`). Nothing is written without an `Approved` verdict
//! from the broker, which is the only place a verdict comes from.
use super::approval_broker::{self as broker, Ask, Verdict};
use super::settings_route;
use super::settings_tools::{self as tools, SetPlan, ToolContext};
use crate::{api, Server};
use serde_json::{json, Value};

const ASSISTANT: &str = "__assistant__";

/// What the endpoint answers: `Ok` is a result the agent reads as done, `Err` is marked as an error.
pub(crate) type Answer = Result<Value, Refusal>;
pub(crate) enum Refusal {
    /// A plain error text (a bad argument, a failed write).
    Text(String),
    /// The user's approval was not given: final, as JSON.
    NotApproved(Value),
}

/// A call PPM did not carry out because the approval was not given. Final: the agent must not retry it or reach the same
/// result another way unless the user asks.
pub(crate) fn not_approved(action: &str, verdict: &Verdict) -> Refusal {
    not_approved_with(action, verdict, &json!({}))
}

/// The same, with the call's own input listed between the reason and the note (the schedule and git families do).
pub(crate) fn not_approved_with(action: &str, verdict: &Verdict, details: &Value) -> Refusal {
    let mut out = json!({
        "outcome": verdict.outcome(),
        "action": action,
        "reason": verdict.reason(),
    });
    for (k, v) in details.as_object().into_iter().flatten() {
        out[k] = v.clone();
    }
    out["note"] = json!("Nothing was done, and this is final: do not retry, ask again or reach the same result another way unless the user asks.");
    Refusal::NotApproved(out)
}

/// Puts PPM's public address in front of every settings link a refusal or `settings_get` hands out, so the user can
/// open the exact field from Telegram too: the tunnel, else the Tailscale Service, else localhost, never the LAN
/// address (as notifications build theirs, `notifications::cached_link_base`).
pub(crate) fn absolute_settings_links(s: &Server, text: &str) -> String {
    with_base(&crate::notifications::cached_link_base(s), text)
}

fn with_base(base: &str, text: &str) -> String {
    text.replace("/?openSettings=", &format!("{}/?openSettings=", base.trim_end_matches('/')))
}

/// `settings_set` (`undo` false) or `settings_undo`, for the Assistant session `session`.
pub(crate) async fn call(s: &Server, session: &str, undo: bool, args: Value) -> Answer {
    let on = api::db(s.clone(), |db| Ok(tools::tools_on(db))).await.unwrap_or(false);
    if !on {
        return Err(Refusal::Text(tools::OFF.into()));
    }
    // Who started the turn is read as the call arrives, not after a card that may have waited.
    let ctx = ToolContext {
        session_id: Some(session.to_owned()),
        origin: s.chats.turn_origin(ASSISTANT, session).map_or("ppm", |o| o.change_origin()),
    };
    let route = settings_route::in_process(s.clone());
    if undo {
        let plan = api::db(s.clone(), move |db| Ok(tools::plan_undo(db, &args))).await.map_err(|e| Refusal::Text(e.1))?.map_err(Refusal::Text)?;
        let ask = Ask { tool: "settings_undo", input: json!({"changeId":plan.change_id,"key":plan.key,"value":plan.value}), summary: plan.summary.clone(), connection_id: None, touches_private: false, always_ask: plan.always_ask.clone() };
        let verdict = broker::request(s, ASSISTANT, session, ask).await;
        let Verdict::Approved { auto } = verdict else { return Err(not_approved(&format!("undo the change to {}", plan.label), &verdict)) };
        return tools::apply_undo(s, &route, &ctx, &plan, auto).await.map_err(Refusal::Text);
    }
    let plan = match api::db(s.clone(), move |db| Ok(tools::plan_set(db, &args))).await.map_err(|e| Refusal::Text(e.1))?.map_err(Refusal::Text)? {
        SetPlan::Unchanged => return Ok(tools::unchanged_answer()),
        SetPlan::Ready(plan) => plan,
    };
    let changes: Vec<Value> = plan.planned.iter().map(|p| json!({"key":p.key,"value":p.after})).collect();
    let ask = Ask { tool: "settings_set", input: json!({"changes":changes}), summary: plan.summary.clone(), connection_id: None, touches_private: false, always_ask: plan.always_ask.clone() };
    let verdict = broker::request(s, ASSISTANT, session, ask).await;
    let Verdict::Approved { auto } = verdict else {
        let mut labels = vec![];
        for p in &plan.planned {
            labels.push(tools::label_of(s, &p.key).await);
        }
        return Err(not_approved(&format!("change {}", labels.join(", ")), &verdict));
    };
    tools::apply_set(s, &route, &ctx, &plan, auto).await.map_err(Refusal::Text)
}

#[cfg(test)]
mod link_tests {
    #[test]
    fn a_settings_link_gets_the_public_address_in_front() {
        let text = "Hand the user this link to the exact field: /?openSettings=general&settingsField=auth.password.";
        assert_eq!(
            super::with_base("https://ppm.example.org/", text),
            "Hand the user this link to the exact field: https://ppm.example.org/?openSettings=general&settingsField=auth.password."
        );
        assert_eq!(super::with_base("http://localhost:8080", "no link"), "no link");
    }
}
