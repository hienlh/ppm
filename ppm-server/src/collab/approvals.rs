use super::*;
use axum::body::Bytes;
use serde_json::Value;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::oneshot;

const GONE: &str = "This request is no longer waiting: it was answered, cancelled or timed out.";
struct Pending {
    session: String,
    project: String,
    project_path: String,
    input: Value,
    allow_session: bool,
    /// When the card gives up on its own (milliseconds since the epoch): shown wherever the card is mirrored.
    expires_at: i64,
    answer: oneshot::Sender<String>,
}
#[derive(Clone, Default)]
pub(crate) struct Approvals(Arc<Mutex<HashMap<String, Pending>>>);

impl Approvals {
    /// When a waiting card gives up (`collabApprovalBroker.expiresAt`); None once it no longer waits.
    pub(crate) fn expires_at(&self, id: &str) -> Option<i64> {
        self.0.lock().unwrap().get(id).map(|p| p.expires_at)
    }
    pub(crate) fn cancel(&self,session:&str){
        self.0.lock().unwrap().retain(|_,entry|entry.session!=session);
    }
    pub(crate) fn has(&self, id: &str) -> bool {
        self.0.lock().unwrap().contains_key(id)
    }
    #[cfg(test)]
    pub(crate) fn pending_id_for(&self, session: &str) -> Option<String> {
        self.0.lock().unwrap().iter().find(|(_, p)| p.session == session).map(|(id, _)| id.clone())
    }
    #[cfg(test)]
    pub(crate) fn pending_input(&self, id: &str) -> Option<Value> {
        self.0.lock().unwrap().get(id).map(|p| p.input.clone())
    }
    #[cfg(test)]
    pub(crate) fn settle_test(&self, id: &str, answer: &str) -> bool {
        self.0.lock().unwrap().remove(id).is_some_and(|p| p.answer.send(answer.into()).is_ok())
    }
    /// Settles a pending `ppm:session_collab` approval pressed on Telegram or an Assistant card
    /// (`chat-collab-approval-relay.ts`). Never allows AI (`"assistant"`) or WS to settle here,
    /// and never allows cards whose deciding input is incomplete (e.g., script schedules).
    pub(crate) fn settle_from_server(
        &self,
        s: &Server,
        session_ids: &[&str],
        request_id: &str,
        approved: bool,
        remember: bool,
        by: &'static str,
    ) -> bool {
        if !matches!(by, "telegram" | "assistant_card") {
            return false;
        }
        let entry = {
            let mut store = self.0.lock().unwrap();
            let Some(pending) = store.get(request_id) else {
                return false;
            };
            if !session_ids.iter().any(|sid| *sid == pending.session) {
                return false;
            }
            if approved
                && !crate::assistant::telegram::deciding_input::deciding_input(&json!({
                    "tool": "ppm:session_collab",
                    "input": pending.input,
                }))
                .complete
            {
                return false;
            }
            store.remove(request_id).unwrap()
        };
        let decision = if approved { "allow_once" } else { "deny" };
        if entry.answer.send(decision.into()).is_err() {
            return false;
        }
        crate::chat::remembered_approvals::record_answer_sync(
            s,
            "ppm:session_collab",
            &entry.input,
            &entry.project_path,
            &entry.project,
            approved,
            remember,
            by,
        );
        true
    }
}
struct Card {
    server: Server,
    project: String,
    session: String,
    id: String,
    answer: Option<String>,
}
impl Drop for Card {
    fn drop(&mut self) {
        self.server
            .collab_approvals
            .0
            .lock()
            .unwrap()
            .remove(&self.id);
        self.server.chats.clear_card(
            &self.project,
            &self.session,
            &self.id,
            self.answer.as_deref(),
        );
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Outcome {
    Allowed(String),
    Refused { reason: &'static str, message: String },
}

/// Maps an Assistant `ppm:session_collab` approval payload to the Full-mode session tool name
/// (`FULL_MODE_SESSION_TOOLS` in `assistant-full-mode.ts`, `assistantFullModeAllows` in `collab-env.ts`).
/// Only `create` and `message` cards are answered by Full mode; pair-limit, escalation, and schedule cards keep asking.
fn full_mode_session_tool(input: &Value) -> Option<&'static str> {
    match input["kind"].as_str() {
        Some("create") => Some("create_session"),
        Some("message") => Some("send_to_session"),
        _ => None,
    }
}

pub(crate) async fn request(
    s: &Server,
    project: &str,
    session: &str,
    input: Value,
    allow_session: bool,
) -> Outcome {
    if s.chats.any_turn_origin(session) == Some(crate::assistant::full_mode::TurnOrigin::Watch) {
        return Outcome::Refused {
            reason: "unattended",
            message: crate::assistant::full_mode::UNATTENDED_REFUSAL.into(),
        };
    }
    if project == crate::assistant::sessions::PROJECT {
        if let Some(tool) = full_mode_session_tool(&input) {
            let mut rest = input.clone();
            if let Some(map) = rest.as_object_mut() {
                map.remove("kind");
            }
            let origin = s.chats.turn_origin(project, session);
            let action = crate::assistant::full_mode::FullModeAction {
                tool,
                input: &rest,
                connection_id: None,
                touches_private: false,
                always_ask: None,
            };
            if crate::assistant::approval_broker::try_full_mode(s, session, origin, &action).await {
                return Outcome::Allowed("allow_once".into());
            }
        }
    }
    if s.collab_approvals
        .0
        .lock()
        .unwrap()
        .values()
        .any(|p| p.session == session)
    {
        return Outcome::Refused {
            reason: "busy",
            message: "Another request is already waiting for the user's answer in this chat; wait for it, then call again.".into(),
        };
    }
    let project_path = if project == "__assistant__" {
        String::new()
    } else {
        let proj = project.to_owned();
        api::db(s.clone(), move |db| api::project_path(db, &proj))
            .await
            .unwrap_or_default()
    };
    if let Some(rule) = crate::chat::remembered_approvals::rule_for(
        s,
        "ppm:session_collab",
        &input,
        &project_path,
        project,
        false,
    )
    .await
    {
        let auto_id = format!("remembered-{}", uuid::Uuid::new_v4());
        s.chats
            .emit_auto_approved(project, session, &auto_id, "ppm:session_collab", &rule);
        return Outcome::Allowed("allow_once".into());
    }
    let remember = crate::chat::remembered_approvals::offer_for(
        s,
        "ppm:session_collab",
        &input,
        &project_path,
        project,
    )
    .await;
    let id = uuid::Uuid::new_v4().to_string();
    let (tx, rx) = oneshot::channel();
    {
        let mut store = s.collab_approvals.0.lock().unwrap();
        if store.values().any(|p| p.session == session) {
            return Outcome::Refused {
                reason: "busy",
                message: "Another request is already waiting for the user's answer in this chat; wait for it, then call again.".into(),
            };
        }
        store.insert(
            id.clone(),
            Pending {
                session: session.to_string(),
                project: project.to_string(),
                project_path,
                input: input.clone(),
                allow_session,
                expires_at: crate::assistant::startup::now_ms() + 3_600_000,
                answer: tx,
            },
        );
    }
    let mut card = Card {
        server: s.clone(),
        project: project.into(),
        session: session.into(),
        id: id.clone(),
        answer: None,
    };
    let mut event = json!({"type":"approval_request","requestId":id,"tool":"ppm:session_collab","input":input,"origin":"ppm"});
    if let Some(rem) = remember {
        event["remember"] = rem;
    }
    if !s.chats.offer_card(project, session, event) {
        return Outcome::Refused {
            reason: "no-chat",
            message: "This chat is not open in PPM, so the user cannot be asked. Nothing was done.".into(),
        };
    }
    let answer = match tokio::time::timeout(Duration::from_secs(3600), rx).await {
        Err(_) => {
            return Outcome::Refused {
                reason: "timeout",
                message: "The user did not answer within 60 minutes, so nothing was done.".into(),
            }
        }
        Ok(Err(_)) => {
            return Outcome::Refused {
                reason: "cancelled",
                message: "The call was cancelled before the user answered.".into(),
            }
        }
        Ok(Ok(a)) => a,
    };
    card.answer = Some(answer.clone());
    if answer == "deny" {
        Outcome::Refused {
            reason: "denied",
            message: "The user said no, so nothing was done. Do not ask again in this turn.".into(),
        }
    } else {
        Outcome::Allowed(answer)
    }
}

pub(crate) async fn ask(
    s: &Server,
    project: &str,
    session: &str,
    input: Value,
    allow_session: bool,
) -> Result<String, String> {
    match request(s, project, session, input, allow_session).await {
        Outcome::Allowed(answer) => Ok(answer),
        Outcome::Refused { message, .. } => Err(message),
    }
}
pub(super) async fn answer(State(s): State<Server>, Path(id): Path<String>, body: Bytes) -> Reply {
    let value: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let answer = value["answer"].as_str().unwrap_or("").to_owned();
    let remember = value["remember"] == true;
    let removed = {
        let mut store = s.collab_approvals.0.lock().unwrap();
        let entry = store
            .get(&id)
            .ok_or_else(|| Failure(StatusCode::NOT_FOUND, GONE.into()))?;
        if !(matches!(answer.as_str(), "allow_once" | "deny")
            || entry.allow_session && answer == "allow_session")
        {
            let choices = if entry.allow_session {
                "allow_once, allow_session, deny"
            } else {
                "allow_once, deny"
            };
            return Err(api::bad(format!("answer must be one of: {choices}")));
        }
        store.remove(&id).unwrap()
    };
    removed
        .answer
        .send(answer.clone())
        .map_err(|_| Failure(StatusCode::NOT_FOUND, GONE.into()))?;
    // The broker has the answer: remembering it is a task of its own, so a caller that goes away here cannot lose it;
    // the reply still waits for it.
    let (server, approved) = (s.clone(), answer != "deny");
    let _ = tokio::spawn(async move {
        crate::chat::remembered_approvals::record_answer(
            &server,
            "ppm:session_collab",
            &removed.input,
            &removed.project_path,
            &removed.project,
            approved,
            remember,
            "ws",
        )
        .await;
    })
    .await;
    Ok(api::ok(json!({"answer":answer})))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_mode_session_tool_matches_only_create_and_message() {
        assert_eq!(full_mode_session_tool(&json!({"kind": "create"})), Some("create_session"));
        assert_eq!(full_mode_session_tool(&json!({"kind": "message"})), Some("send_to_session"));
        for kind in ["escalation", "pair_limit", "schedule", "other"] {
            assert_eq!(full_mode_session_tool(&json!({"kind": kind})), None, "{kind}");
        }
        assert_eq!(full_mode_session_tool(&json!({})), None);
    }
}
