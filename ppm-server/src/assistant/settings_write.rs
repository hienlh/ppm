//! `settings_set` and `settings_undo` on the Assistant's MCP endpoint. One card covers a whole call: Full mode skips it when
//! every change is `direct` (and the turn is the user's), any `card` setting makes it show. After Allow every value is read
//! again; if one moved while the card waited nothing is written (`stale`). Nothing is written without an `Approved` verdict
//! from the broker, which is the only place a verdict comes from.
use super::approval_broker::{self as broker, Ask, Verdict};
use super::card_grant;
use super::full_mode::{TurnOrigin, UNATTENDED_REFUSAL};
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
    if let Some(answer) = set_by_card_grant(s, session, &plan, &route, &ctx).await {
        return answer;
    }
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

/// `settings_set` in a turn PPM started on its own, through the one door `card_grant` keeps open: `None` when the turn is
/// not such a turn or none of the manager messages it carries names a card (the broker then refuses it as before); else
/// the call's answer. The cards named are read from the wake queue's own notices of the turn, never from any text.
async fn set_by_card_grant(s: &Server, session: &str, plan: &tools::Plan, route: &settings_route::CallRoute, ctx: &ToolContext) -> Option<Answer> {
    if !s.chats.turn_origin(ASSISTANT, session).is_some_and(TurnOrigin::is_unattended) {
        return None;
    }
    let news: Vec<Value> = super::startup::started()
        .map(|st| st.queue.carried_items(session, crate::ai_messages::wake_source::SOURCE_NAME))
        .unwrap_or_default()
        .into_iter()
        .filter_map(|item| item.news)
        .collect();
    let cited = card_grant::cited(&news);
    if cited.is_empty() {
        return None;
    }
    Some(apply_card_grant(s, session, plan, route, ctx, cited).await)
}

/// The grant itself, once the turn is known to be PPM's own and to carry `cited`: find the card whose press names every
/// planned change, mark it used, make the changes (history approval `card`, noting the card) and record how it ended.
pub(crate) async fn apply_card_grant(s: &Server, session: &str, plan: &tools::Plan, route: &settings_route::CallRoute, ctx: &ToolContext, cited: Vec<card_grant::Cited>) -> Answer {
    let now = crate::notifications::now_ms();
    let (planned, always_ask, sid) = (plan.planned.clone(), plan.always_ask.clone(), session.to_owned());
    let found = api::db(s.clone(), move |db| {
        let found = card_grant::find(db, &cited, &planned, always_ask.as_deref(), now)?;
        if let Ok(grant) = &found {
            if !card_grant::claim(db, &grant.card_id, &sid, now)? {
                return Ok(Err(format!("card {}: its changes were already made once", card_grant::short(&grant.card_id))));
            }
        }
        Ok(found)
    })
    .await;
    let grant = match found {
        Ok(Ok(grant)) => grant,
        Ok(Err(why)) => return Err(Refusal::Text(format!("{UNATTENDED_REFUSAL} No card the user answered allows this change: {why}."))),
        Err(e) => return Err(Refusal::Text(e.1)),
    };
    // Recorded as a change allowed on a card (the history table takes `full`, `card` or `user`), naming the card.
    let note = format!("The user's choice “{}” on card {}", grant.choice, card_grant::short(&grant.card_id));
    let result = tools::apply_set_tracked(s, route, ctx, plan, "card", Some(note)).await;
    let (card_id, planned) = (grant.card_id.clone(), plan.planned.clone());
    let outcome: Result<(bool, Vec<i64>), (String, Vec<i64>)> = match &result {
        Ok(v) => Ok((v["outcome"] == "changed", v["changes"].as_array().into_iter().flatten().filter_map(|r| r["changeId"].as_i64()).collect())),
        Err(failed) => Err((failed.error.clone(), failed.change_ids.clone())),
    };
    let finished = api::db(s.clone(), move |db| {
        let how = match &outcome {
            Ok((true, ids)) => card_grant::Finish::Used { change_ids: ids, changes: &planned },
            Ok((false, _)) => card_grant::Finish::Release,
            Err((error, ids)) => card_grant::Finish::Failed { note: error, change_ids: ids },
        };
        Ok(card_grant::finish(db, &card_id, how, crate::notifications::now_ms())?)
    })
    .await;
    if let Err(e) = finished {
        // The grant stays claimed, which refuses it again (fails closed); the log says why the card is stuck.
        plog!(Warn, "assistant-cards", session, "card grant {}: recording how it ended failed: {}", card_grant::short(&grant.card_id), e.1);
    }
    plog!(Info, "assistant-cards", session, "card grant {}: settings_set {}", card_grant::short(&grant.card_id), result.as_ref().map_or("failed", |v| v["outcome"].as_str().unwrap_or("?")));
    result
        .map(|mut v| {
            v["grant"] = json!({"card": grant.card_id, "choice": grant.choice, "note": "Made because the user pressed this answer on the card. It allows this once, and nothing else in this turn."});
            v
        })
        .map_err(|failed| Refusal::Text(failed.error))
}

/// The card-verified grant end to end, against the real schema and the real settings routes: the user's press on a
/// manager's card lets one `settings_set` through, the change lands with its history row and its Undo, and the card
/// is spent.
#[cfg(test)]
mod card_grant_round_trip_tests {
    use super::*;
    use crate::assistant::card_grant::Cited;
    use crate::assistant::settings_route::in_process;
    use crate::assistant::settings_tools::{apply_undo, plan_set, plan_undo, SetPlan};

    const CARD: &str = "29bb22be-1111-4222-8333-444455556666";
    const LONDON: &str = "Europe/London";

    #[tokio::test]
    async fn a_pressed_card_lets_its_change_through_once_with_history_and_undo() {
        let tmp = tempfile::tempdir().unwrap();
        let server = crate::test_server(tmp.path());
        let db = || crate::storage::open_db_file(&server.home, &server.db_file, Some(server.db_id)).unwrap();
        let zone = || match crate::assistant::settings_entries::lookup(&db(), "assistant.timezone") {
            crate::assistant::settings_catalog::Lookup::Setting(e) => (e.read)(&db()),
            _ => panic!("the zone is a setting"),
        };
        // A zone to start from (Undo puts back a value; it does not clear one that was never set).
        let ctx = ToolContext { session_id: Some("miu".into()), origin: "ppm" };
        let SetPlan::Ready(start) = plan_set(&db(), &json!({"changes":[{"key":"assistant.timezone","value":"Asia/Saigon"}]})).unwrap() else { panic!("a change") };
        crate::assistant::settings_tools::apply_set(&server, &in_process(server.clone()), &ctx, &start, true).await.unwrap();
        let was = zone();
        assert_eq!(was, json!("Asia/Saigon"));
        {
            let db = db();
            db.execute("INSERT INTO projects(name,path,sort_order) VALUES('ppm','/p/ppm',0)", []).unwrap();
            db.execute("INSERT INTO chat_sessions(id,project,title,created) VALUES('mgr-ppm','ppm','QL PPM','now')", []).unwrap();
            let now = crate::notifications::now_ms();
            let effects = json!([{"setting":"assistant.timezone","value":LONDON,"label":"Time zone","shown":LONDON,"before":was}]);
            let answer = json!({"by":"user","channel":"telegram","at":now - 60_000,"choice":{"id":"london","label":"Move all to London"},"effects":effects});
            db.execute(
                "INSERT INTO assistant_cards(id,kind,project_key,session_id,title,body,payload_json,status,answer_json,created_at,updated_at)
                 VALUES(?1,'needs_decision','/p/ppm','mgr-ppm','Zone?','','{}','answered',?2,?3,?3)",
                rusqlite::params![CARD, answer.to_string(), now - 120_000],
            )
            .unwrap();
        }
        let cited = || vec![Cited { card: CARD[..8].into(), from_session: "mgr-ppm".into() }];
        let SetPlan::Ready(plan) = plan_set(&db(), &json!({"changes":[{"key":"assistant.timezone","value":LONDON}]})).unwrap() else { panic!("a change") };

        let Ok(done) = apply_card_grant(&server, "miu", &plan, &in_process(server.clone()), &ctx, cited()).await else { panic!("the press allows it") };
        assert_eq!(done["outcome"], "changed", "{done}");
        assert_eq!(done["approval"], "card");
        assert_eq!(done["grant"]["card"], CARD);
        assert_eq!(zone(), json!(LONDON));
        let id = done["changes"][0]["changeId"].as_i64().expect("a history row");
        let row = crate::assistant::settings_log::get(&db(), id).unwrap().unwrap();
        assert_eq!(row["approval"], "card");
        assert!(row["note"].as_str().unwrap().contains("on card 29bb22be"), "{row}");
        let card = crate::assistant::card_store::read(&db(), CARD).unwrap().unwrap();
        assert_eq!(card["answer"]["grant"]["state"], "used");
        assert_eq!(card["answer"]["grant"]["changeIds"], json!([id]));

        // Used once: the same call again is refused, and nothing else is written.
        let Err(Refusal::Text(again)) = apply_card_grant(&server, "miu", &plan, &in_process(server.clone()), &ctx, cited()).await else { panic!("used once") };
        assert!(again.contains("already made once"), "{again}");

        // The user's Undo puts the old zone back, from the history row the grant wrote.
        let undo = plan_undo(&db(), &json!({"changeId": id})).unwrap();
        apply_undo(&server, &in_process(server.clone()), &ctx, &undo, false).await.unwrap();
        assert_eq!(zone(), was);
    }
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
