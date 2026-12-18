//! A manager's explicit answer to a durable reply on the original card.
use super::report_tools::{manager_for_session, owns_card_as_manager, NOT_A_MANAGER};
use crate::{
    api::{self, Failure},
    mcp_http::text_result,
    Server,
};
use serde_json::{Map, Value};
pub fn args_error(a: &Map<String, Value>) -> Option<String> {
    if a.keys()
        .any(|k| !matches!(k.as_str(), "card" | "reply_id" | "body" | "outcome" | "result_card" | "needs"))
    {
        return Some("Unknown report_reply field".into());
    }
    for k in ["card", "reply_id", "body"] {
        if !a.get(k).and_then(Value::as_str).is_some_and(|s| !s.trim().is_empty()) {
            return Some(format!("{k} is required"));
        }
    }
    if a["body"].as_str().unwrap().encode_utf16().count() > 12_000 {
        return Some("body exceeds 12000 characters".into());
    }
    if !matches!(a.get("outcome").and_then(Value::as_str), Some("progress" | "result" | "blocked")) {
        return Some("outcome must be progress, result or blocked".into());
    }
    if a.get("result_card")
        .is_some_and(|v| !v.as_str().is_some_and(|s| !s.trim().is_empty()))
    {
        return Some("Invalid result_card".into());
    }
    if a.get("needs").is_some_and(|n| !n.is_null()) && a["outcome"] != "blocked" {
        return Some("`needs` goes only with outcome blocked".into());
    }
    None
}
pub async fn call(s: Server, session: String, raw: Value) -> Result<Value, Failure> {
    let a = raw.as_object().cloned().unwrap_or_default();
    if let Some(e) = args_error(&a) {
        return Ok(text_result(&e, true));
    }
    // Who can lift the blocker, when it is not the user: checked before anything changes, handed over after.
    let needs = match crate::ai_messages::blocked::check(&s, &session, &raw, Ok(())).await {
        Ok(n) => n,
        Err(e) => return Ok(text_result(&e, true)),
    };
    let caller_session = session.clone();
    let (reference, linked) = (
        a["card"].as_str().unwrap().to_owned(),
        a.get("result_card").and_then(Value::as_str).map(str::to_owned),
    );
    let resolved = api::db(s.clone(), move |db| {
        let Some(caller) = manager_for_session(db, &session)? else {
            return Ok(Err(NOT_A_MANAGER.to_owned()));
        };
        let resolve = |reference: &str| -> Result<String, String> {
            let card = super::card_reply_requests::resolve_card(db, reference)
                .map_err(|_| "Could not read card".to_owned())?
                .ok_or_else(|| "No unique matching card".to_owned())?;
            if !owns_card_as_manager(&caller.project_key, &card) {
                return Err("That card does not belong to this manager".into());
            }
            Ok(card["id"].as_str().unwrap().to_owned())
        };
        Ok(resolve(&reference).and_then(|card| linked.as_deref().map(resolve).transpose().map(|linked| (card, linked))))
    })
    .await?;
    let (card, linked) = match resolved {
        Ok(v) => v,
        Err(e) => return Ok(text_result(&e, true)),
    };
    let mut out = super::card_reply_service::answer(
        s.clone(),
        &card,
        a["reply_id"].as_str().unwrap(),
        a["body"].as_str().unwrap(),
        a["outcome"].as_str().unwrap(),
        linked.as_deref(),
    )
    .await?;
    if let Some((from, ask)) = needs {
        // A blocker on an urgent card is urgent too: the hand-off passes quiet hours like the card did.
        let id = card.clone();
        let urgent = api::db(s.clone(), move |db| Ok(super::card_store::read(db, &id)?.is_some_and(|c| c["kind"] == "urgent")))
            .await
            .unwrap_or(false);
        out["handedTo"] = crate::ai_messages::blocked::hand(&s, &caller_session, &card, from, ask, urgent, false).await;
    }
    Ok(text_result(&out.to_string(), false))
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[tokio::test]
    async fn only_current_project_manager_can_return_a_result() {
        let temp = tempfile::tempdir().unwrap();
        let s = crate::test_server(temp.path());
        let db = crate::storage::open_known(&s.home, Some(s.db_id)).unwrap();
        db.execute("INSERT INTO manager_chats(project_key,project_path,session_id,provider_id,assigned_by,assigned_at) VALUES('/one','/one','manager','claude','user',1),('/two','/two','other','claude','user',1)",[]).unwrap();
        let card = "12345678-1234-1234-1234-123456789012";
        db.execute("INSERT INTO assistant_cards(id,kind,title,body,payload_json,status,project_key,session_id,created_at,updated_at) VALUES(?,'needs_decision','Review','','{}','answered','/one','manager',0,0)",[card]).unwrap();
        super::super::card_reply_requests::create(&db, card, "reply", "manager", &json!({}), "Revise", 0).unwrap();
        let args = json!({"card":"12345678","reply_id":"reply","body":"Revised result","outcome":"result"});
        for sid in ["child", "other"] {
            assert_eq!(call(s.clone(), sid.into(), args.clone()).await.unwrap()["isError"], true);
        }
        let result = call(s.clone(), "manager".into(), args).await.unwrap();
        assert_ne!(result["isError"], true, "{result}");
        assert_eq!(
            super::super::card_reply_requests::get(&db, card, "reply").unwrap().unwrap()["state"],
            "result"
        );
    }
    #[test]
    fn requires_explicit_card_round_and_result() {
        let valid = json!({"card":"c","reply_id":"r","body":"Result","outcome":"result"});
        assert!(args_error(valid.as_object().unwrap()).is_none());
        for key in ["card", "reply_id", "body", "outcome"] {
            let mut v = valid.clone();
            v.as_object_mut().unwrap().remove(key);
            assert!(args_error(v.as_object().unwrap()).is_some());
        }
        let mut v = valid.clone();
        v["approve"] = json!(true);
        assert!(args_error(v.as_object().unwrap()).is_some());
        let mut v = valid;
        v["needs"] = json!({"from":"assistant","ask":"Open it"});
        assert!(args_error(v.as_object().unwrap()).unwrap().contains("only with outcome blocked"));
        v["outcome"] = json!("blocked");
        assert!(args_error(v.as_object().unwrap()).is_none());
    }
}
